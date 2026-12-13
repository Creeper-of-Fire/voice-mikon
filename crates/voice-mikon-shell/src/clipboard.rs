//! 剪贴板读写（Win32 API，不走任何剪贴板库）。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Interop/ClipboardService.cs`。
//!
//! ── 三条不能破的规矩（来自仓库 `AGENTS.md` + Python 源码的踩坑记录）──
//!
//! 1. **写入必须带 owner**（本模块的 message-only 窗口）。
//!    `OpenClipboard(NULL)` 写入的话，第三方剪贴板管理器（Ditto 一类）查不到来源，
//!    只能把识别文本标注成"用户正聚焦的那个应用" —— 带上我们自己的 owner 窗口，
//!    来源标注才归位。别改回 `OpenClipboard(0)`。
//!
//! 2. **owner 窗口必须活在长命线程上**。
//!    Windows 规矩：owner 窗口被销毁时，系统连带清空剪贴板；而 owner 窗口属于
//!    创建它的线程，线程一退出窗口就被系统销毁。生产环境里 owner 窗口固定在
//!    **主线程**创建（进程活多久窗口就活多久）；别的线程只复用、不重建
//!    （拿不到就返回 0 → 降级为无 owner，功能不受影响）。
//!
//! 3. **写入要读回校验**。
//!    `SetClipboardData` 返回非零只说明"系统收下了这块内存"，不代表剪贴板里真的有
//!    这份内容（被别人占着、写完立刻被覆盖、owner 窗口已失效都会让"写入成功"
//!    变成一句空话）。实测症状：程序报"已复制成功"，剪贴板里什么都没有。

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use voice_mikon_core::traits::{Clipboard, ClipboardResult};
use voice_mikon_utils::{get_logger, Logger};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM,
    ERROR_CLASS_ALREADY_EXISTS,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, IsWindow, RegisterClassExW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WNDCLASSEXW, HWND_MESSAGE, WM_DESTROY,
};

/// 成功（原因码是空串）。
pub const WRITE_REASON_OK: &str = "";

/// 剪贴板被别人占着，开不了。
pub const WRITE_REASON_OPEN_FAILED: &str = "open_failed";

/// `SetClipboardData` 没成功。
pub const WRITE_REASON_WRITE_FAILED: &str = "write_failed";

/// 写完读回来对不上。
pub const WRITE_REASON_VERIFY_FAILED: &str = "verify_failed";

/// 写失败时的重试次数（`SetClipboardData` 偶发 1418 时用）。
pub const WRITE_RETRY_ATTEMPTS: u32 = 3;

/// 打开剪贴板的重试节奏：等间隔 10 次 × 50ms，总窗口 ~0.5s。
///
/// 剪贴板是全局资源，别的进程可能正占着它（`OpenClipboard` 会失败）。
/// 提到 10 × 50ms 是因为第三方剪贴板管理器（Ditto 一类）稍微多占用一会儿，
/// 写入就直接失败；而失败之后拿不出任何证据说明"到底写没写进去"。
///
/// ⚠ 这个窗口只影响"打不开板"这一件事；"读失败"与"里面没有文本"的区分语义一点没动。
const OPEN_RETRY_DELAYS_MS: [u64; 10] = [50; 10];

/// owner 窗口的类名。
///
/// 类名会跟着 owner 窗口一起被第三方剪贴板管理器查到（来源标注就是冲它来的），
/// 所以别用 `"VoiceMikonCSharp…"` 那种带实现语言的名字 —— 换了实现就该换名字。
const OWNER_CLASS_NAME: &str = "VoiceMikonRustClipboardOwner";

/// `CF_UNICODETEXT` (13)：剪贴板里的 Unicode 文本格式。
///
/// windows crate 把这个常量放在 `Win32::System::Ole`（还要多开一个 feature），
/// 而 `GetClipboardData` / `SetClipboardData` 收的就是裸 `u32`，这里直接写死
/// 数值，省得为一个常量多拉一整个模块。
const CF_UNICODETEXT: u32 = 13;

/// owner 窗口的进程级状态。
///
/// 窗口本身是**进程级唯一**的（C# 版也是静态字段）—— 窗口过程是个裸函数指针，
/// 拿不到实例，所以状态只能放全局。
struct OwnerState {
    /// owner 窗口句柄（0 = 还没有 / 建不出来）。
    ///
    /// 存 `isize` 而不是 `HWND`：`HWND` 是裸指针 newtype，不是 `Send`，
    /// 放进 `static Mutex` 会直接编译不过。
    hwnd: isize,
    /// 窗口类是否已注册。
    class_registered: bool,
}

static OWNER: Mutex<OwnerState> = Mutex::new(OwnerState {
    hwnd: 0,
    class_registered: false,
});

/// 正在主动销毁 owner 窗口（`Drop` 里置位）。
///
/// 用原子而不是 `OWNER` 锁：窗口过程会在 `CreateWindowExW` / `DestroyWindow`
/// 内部被同步回调，那时 `OWNER` 锁正被调用方握着 —— parking_lot 的锁不可重入，
/// 在窗口过程里再锁一次就是死锁。
static OWNER_DESTROYING: AtomicBool = AtomicBool::new(false);

fn log() -> Logger {
    get_logger("win32.clipboard")
}

/// 剪贴板服务。
///
/// ⚠ **必须在主线程创建**（生产环境：程序启动早期，和 Python 版
/// `__main__.main` 里 `ensure_owner_window()` 一个位置）。构造时把当前线程记成
/// "owner 线程"，之后只有这个线程会建 owner 窗口；别的线程（录音线程、UI 线程池）
/// 来了**只复用**已有窗口，拿不到就降级为无 owner。
pub struct ClipboardService {
    /// owner 线程（Win32 线程 ID）。
    owner_thread_id: u32,
}

impl ClipboardService {
    /// 创建一个剪贴板服务，把**当前线程**记成 owner 线程。
    pub fn new() -> Self {
        // SAFETY: 纯线程查询，无参数、无副作用。
        let owner_thread_id = unsafe { GetCurrentThreadId() };
        Self { owner_thread_id }
    }

    /// owner 窗口句柄（0 = 还没有 / 建不出来）。
    pub fn owner_window(&self) -> isize {
        ensure_owner_window(self.owner_thread_id).0 as isize
    }

    /// 读回校验用的写入：写完**关板再读**，读回来的必须就是刚写的那份。
    fn write_text_verified(&self, text: &str) -> ClipboardResult {
        let owner = ensure_owner_window(self.owner_thread_id);

        let mut written = match open_clipboard(owner) {
            Some(_guard) => write_text_locked(text),
            None => {
                log().warning("剪贴板打不开(可能被别的程序占着),写入失败");
                return ClipboardResult::failed(WRITE_REASON_OPEN_FAILED);
            }
        };

        let mut attempt = 1;
        while !written && attempt <= WRITE_RETRY_ATTEMPTS {
            // 重试：SetClipboardData 偶尔会返回 1418（ERROR_NOT_ENOUGH_QUOTA）——
            // 剪贴板刚被别的消费者（粘贴方、剪贴板管理器、IME）动过的时候，
            // 旧数据的配额还没释放。这种失败是**瞬时**的：等一下、关板重开再写通常就成了。
            let wait = attempt * 500;
            log().debug(format!("写剪贴板失败,等 {wait}ms 后重试（第 {attempt} 次）"));
            std::thread::sleep(Duration::from_millis(wait as u64));

            if let Some(_guard) = open_clipboard(owner) {
                written = write_text_locked(text);
            }
            attempt += 1;
        }

        if !written {
            log().warning("写剪贴板失败(SetClipboardData 没成功)");
            return ClipboardResult::failed(WRITE_REASON_WRITE_FAILED);
        }

        // 读回校验：必须**关板再读** —— 开着板读回来的是自己刚写进内存的那一份，
        // 验的是内存不是剪贴板。
        match self.read_text() {
            Err(_) => {
                log().warning("剪贴板写入后读回失败,当作没写进去");
                ClipboardResult::failed(WRITE_REASON_VERIFY_FAILED)
            }
            Ok(current) if current.as_deref() != Some(text) => {
                log().warning(format!(
                    "剪贴板写入后读回不一致(写入 {} 字,读回 {} 字),当作没写进去",
                    text.chars().count(),
                    current.map(|c| c.chars().count()).unwrap_or(0)
                ));
                ClipboardResult::failed(WRITE_REASON_VERIFY_FAILED)
            }
            Ok(_) => ClipboardResult::success(),
        }
    }
}

impl Default for ClipboardService {
    fn default() -> Self {
        Self::new()
    }
}

impl Clipboard for ClipboardService {
    fn read_text(&self) -> Result<Option<String>, String> {
        // SAFETY: owner 要么是我们自己建的活窗口，要么是空句柄（降级为无 owner）。
        let owner = ensure_owner_window(self.owner_thread_id);
        let _guard = open_clipboard(owner)
            .ok_or_else(|| "剪贴板打不开(可能被别的程序占着)".to_string())?;
        read_text_locked()
    }

    fn write_text(&self, text: &str) -> ClipboardResult {
        self.write_text_verified(text)
    }

    fn sequence_number(&self) -> u32 {
        // SAFETY: 无参数、无副作用的全局序号查询。
        unsafe { GetClipboardSequenceNumber() }
    }

    fn release_ownership(&self) {
        release_ownership_global();
    }
}

impl Drop for ClipboardService {
    /// 退出前：先把所有权转给 NULL（内容留住），再销毁 owner 窗口。
    ///
    /// owner 窗口随进程退出被销毁时，Windows 会**连带清空剪贴板** —— 注入失败时
    /// "识别结果留在剪贴板"的承诺就废了，所以顺序不能反。
    fn drop(&mut self) {
        release_ownership_global();

        let mut state = OWNER.lock();
        if state.hwnd != 0 {
            // 所有权已经转交，销毁窗口不会再连带清空剪贴板。
            OWNER_DESTROYING.store(true, Ordering::SeqCst);
            // SAFETY: 句柄是我们自己建的。DestroyWindow 只能由建窗口的那条线程成功，
            // 在别的线程上 drop 会失败 —— 那就留着窗口随进程退出被系统回收，
            // 顶多是"内容没留住"，不影响功能。
            if let Err(e) = unsafe { DestroyWindow(HWND(state.hwnd as *mut c_void)) } {
                log().debug(format!("销毁剪贴板 owner 窗口失败: {e}"));
            }
            state.hwnd = 0;
        }
    }
}

/// 剪贴板"已打开"守卫：离开作用域必定 `CloseClipboard`。
///
/// 为什么不用 `let _ = ...; CloseClipboard();`：写板路径上有好几处提前 return，
/// 漏关一次板就是全局资源泄漏（别的进程整整一个重试窗口都打不开板）。
struct ClipboardOpen;

impl Drop for ClipboardOpen {
    fn drop(&mut self) {
        // SAFETY: 守卫只在 OpenClipboard 成功之后构造，Drop 与 Open 一一对应。
        // 关板失败 = 剪贴板被本进程锁着不放，别的程序整整一个重试窗口都打不开板 ——
        // 这是全局资源，必须留痕。Drop 里不能再 panic，所以只记日志。
        if let Err(error) = unsafe { CloseClipboard() } {
            log().warning(format!("关闭剪贴板失败: {error}"));
        }
    }
}

/// 打开剪贴板，被占用时按节奏表重试。**带 owner**。
fn open_clipboard(owner: HWND) -> Option<ClipboardOpen> {
    for delay in OPEN_RETRY_DELAYS_MS {
        // SAFETY: owner 是有效窗口句柄或空句柄（NULL = 无 owner），两者都是 OpenClipboard 允许的值。
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return Some(ClipboardOpen);
        }
        std::thread::sleep(Duration::from_millis(delay));
    }

    // 节奏表走完还打不开才是真失败（最后一次 sleep 后再试一下，
    // 保证"尝试次数 = 间隔数 + 1"）。
    // SAFETY: 同上。
    if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
        Some(ClipboardOpen)
    } else {
        None
    }
}

/// 剪贴板**已打开**的前提下读取文本。
///
/// `Ok(None)` = 读到了，但里面没有 `CF_UNICODETEXT` 格式；
/// `Err` = **读失败**（锁内存失败）。这两件事必须分得清：注入层要拿原内容来
/// "用完还回去"，把"读失败"当成"原剪贴板是空的"会让用户的内容被清掉且永远还不回来。
fn read_text_locked() -> Result<Option<String>, String> {
    // SAFETY: 调用方（ClipboardOpen 守卫）保证本线程已打开剪贴板；这里只从句柄表取句柄。
    // windows crate 把"句柄为空"映射成 Err —— 打不开板的情况外层已经挡掉了，
    // 这里的 Err 就是"板上没有 CF_UNICODETEXT 这个格式"，属于**读到了但没有文本**。
    let handle = match unsafe { GetClipboardData(CF_UNICODETEXT) } {
        Ok(handle) => handle,
        Err(_) => return Ok(None),
    };

    let hglobal = HGLOBAL(handle.0);
    // SAFETY: handle 是系统刚交出来的可移动内存句柄；GlobalLock 失败时返回空指针。
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return Err("GlobalLock 失败(读不到剪贴板内存)".to_string());
    }

    // SAFETY: CF_UNICODETEXT 约定这块内存是 NUL 结尾的 UTF-16；只读到 NUL 为止。
    let text = unsafe { utf16_to_string(ptr as *const u16) };
    // SAFETY: 与上面的 GlobalLock 成对。
    let _ = unsafe { GlobalUnlock(hglobal) };

    Ok(Some(text))
}

/// 从 NUL 结尾的 UTF-16 缓冲区读出字符串。
///
/// # Safety
///
/// `ptr` 必须指向一段可读、且以 NUL 结尾的 UTF-16 缓冲区（`CF_UNICODETEXT` 的约定）。
unsafe fn utf16_to_string(ptr: *const u16) -> String {
    let mut len = 0usize;
    // SAFETY: 只在 NUL 之前逐个读，缓冲区以 NUL 结尾所以一定会停下。
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: len 是刚在同一块缓冲区里数出来的长度，范围合法。
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    // 板上偶尔会有非法代理对（别的程序写坏了），lossy 至少不会 panic。
    String::from_utf16_lossy(slice)
}

/// 剪贴板**已打开**的前提下写入文本。
///
/// 顺序是硬要求：**先分配，后清板**。
///
/// 为什么不能反：`EmptyClipboard` 一执行，用户原来那份内容就**没了**（不可撤销）。
/// 而分配内存是会失败的 —— 内存紧张时 `GlobalAlloc` 直接返回 0。"先清板再分配"的
/// 写法在这个失败分支上就是"把用户剪贴板清空了，新内容却没写进去"：用户按 Ctrl+V
/// 贴出空，而且**再也找不回来**。
///
/// `SetClipboardData` 本身**不**清掉板上的其它格式（只替换同格式），所以清板这步
/// 不能省；但它必须发生在写入**之前**，否则新内容会被随后的 `EmptyClipboard` 一起清掉。
fn write_text_locked(text: &str) -> bool {
    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0); // CF_UNICODETEXT 要求 NUL 结尾
    let bytes = utf16.len() * size_of::<u16>();

    // SAFETY: GMEM_MOVEABLE + 非零字节数；分配失败时返回 Err，**此时板还没动**。
    let hmem = match unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) } {
        Ok(hmem) => hmem,
        Err(e) => {
            log().debug(format!("GlobalAlloc 失败(内存紧张),板未改动: {e}"));
            return false;
        }
    };

    // SAFETY: hmem 是刚分配的可移动内存；GlobalLock 失败时返回空指针。
    let ptr = unsafe { GlobalLock(hmem) };
    if ptr.is_null() {
        log().debug("GlobalLock 失败");
        // SAFETY: 内存还没交给系统，自己释放。
        let _ = unsafe { GlobalFree(Some(hmem)) };
        return false;
    }

    // SAFETY: 目标缓冲区是 GlobalAlloc 刚分配的 bytes 字节，源也是 bytes 字节，
    // 两边等长且不重叠（源在 Rust 堆上）。
    unsafe { ptr::copy_nonoverlapping(utf16.as_ptr() as *const u8, ptr as *mut u8, bytes) };
    // SAFETY: 与上面的 GlobalLock 成对。
    let _ = unsafe { GlobalUnlock(hmem) };

    // 内容已经在自己手里了，这才可以动板。
    // SAFETY: 调用方保证本线程已打开剪贴板；失败只记日志（旧内容此时已经没了，
    // 只能继续往下写新内容试试）。
    if let Err(e) = unsafe { EmptyClipboard() } {
        log().debug(format!("EmptyClipboard 失败: {e}"));
    }

    // SAFETY: 句柄交给系统；成功之后**所有权归系统**，绝不能再 free。
    match unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))) } {
        Ok(_) => true,
        Err(e) => {
            log().debug(format!("SetClipboardData 失败({e}),释放内存"));
            // SAFETY: SetClipboardData 失败时内存仍归调用方。
            let _ = unsafe { GlobalFree(Some(hmem)) };
            false
        }
    }
}

/// 退出前把剪贴板所有权还给系统（内容留着）。
///
/// owner 窗口随进程退出被销毁时，Windows 会**连带清空剪贴板** —— 注入失败时
/// "识别结果留在剪贴板"的承诺就废了。所以在退出前先转交所有权（owner 置 NULL）。
///
/// 转交完再**读回核对一次**：这里承诺的是"内容留着"，那就得确认它真的留着。
/// 核对失败只记日志：这条路径跑在退出前，那时已经没有补救余地。
///
/// 核对走的是 `OpenClipboard(NULL)`，**不碰 owner 窗口** —— 本函数可能正在 owner
/// 窗口的 `WM_DESTROY` 里跑，那时去重建 owner 窗口等于在窗口销毁回调里造新窗口，
/// 自己给自己挖坑；同理这里也**绝不能**去锁 `OWNER`。
fn release_ownership_global() {
    let null_owner = HWND(ptr::null_mut());

    let text = {
        let Some(_guard) = open_clipboard(null_owner) else {
            return;
        };

        let Ok(Some(text)) = read_text_locked() else {
            // 读失败 / 板上本来就没有文本：没什么可转交的，别动板。
            return;
        };

        // ⚠ 这里**不能**先 EmptyClipboard：写回一旦失败（SetClipboardData 偶发 1418），
        // 用户剪贴板的内容就永远没了 —— "内容留着"的承诺就废了。
        // write_text_locked 内部本来就有"先分配、后清板"的顺序，直接调它就行。
        if !write_text_locked(&text) {
            log().warning("剪贴板转交失败:写回文本没成功");
            return;
        }

        text
    };

    let Some(_guard) = open_clipboard(null_owner) else {
        log().warning("剪贴板转交后核对失败:剪贴板打不开");
        return;
    };

    match read_text_locked() {
        Ok(after) if after.as_deref() == Some(text.as_str()) => {}
        _ => log().warning("剪贴板转交后读回不一致,内容可能没留住"),
    }
}

/// 拿到剪贴板 owner 窗口句柄，失败返回空句柄（降级为无 owner）。
///
/// 1. 已经有窗口且还活着（`IsWindow`）→ 直接复用；
/// 2. 还没有 → **只在 owner 线程创建**；别的线程来了就返回 0
///    （功能不受影响，只是第三方剪贴板管理器看不到来源）。
fn ensure_owner_window(owner_thread_id: u32) -> HWND {
    let mut state = OWNER.lock();

    if state.hwnd != 0 {
        let hwnd = HWND(state.hwnd as *mut c_void);
        // SAFETY: IsWindow 接受任意句柄值，只做有效性查询。
        // 句柄可能已经随着线程退出而失效 —— 死句柄传给 OpenClipboard 会直接失败
        // （实测：读都读不到剪贴板）。
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return hwnd;
        }

        log().debug("剪贴板 owner 窗口已失效,重建");
        state.hwnd = 0;
    }

    // SAFETY: 纯线程查询。
    if unsafe { GetCurrentThreadId() } != owner_thread_id {
        // 非 owner 线程不建：短命线程建的 owner 会在线程退出时带走剪贴板内容。
        // 等 owner 线程建好即可。
        return HWND(ptr::null_mut());
    }

    let class_name = wide_nul(OWNER_CLASS_NAME);

    // SAFETY: 传 NULL 取当前 exe 的模块句柄。
    let hinstance = match unsafe { GetModuleHandleW(PCWSTR(ptr::null())) } {
        Ok(h) => h,
        Err(e) => {
            log().debug(format!("取模块句柄失败(降级为无 owner): {e}"));
            return HWND(ptr::null_mut());
        }
    };

    if !state.class_registered {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(owner_window_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        // SAFETY: wc 是 windows crate 的类型化定义（布局与系统一致），cbSize 也按它算；
        // lpszClassName 在调用期间有效（RegisterClassExW 会拷贝类名）。
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            // SAFETY: 读线程最近一次错误码，无副作用。
            let err = unsafe { GetLastError() };
            // 已注册（别的线程抢了先）不算失败。
            if err != ERROR_CLASS_ALREADY_EXISTS {
                log().debug(format!("注册 owner 窗口类失败({err:?}),降级为无 owner"));
                return HWND(ptr::null_mut());
            }
        }
        state.class_registered = true;
    }

    // SAFETY: 类名已注册；父窗口传 HWND_MESSAGE 建的是消息专用窗口（不在屏幕上显示）；
    // 样式全 0、尺寸全 0 —— 它只用来当剪贴板 owner，不参与显示。
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(ptr::null()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
    };

    match hwnd {
        Ok(hwnd) => {
            state.hwnd = hwnd.0 as isize;
            log().debug(format!("剪贴板 owner 窗口已创建: 0x{:X}", state.hwnd));
            hwnd
        }
        Err(e) => {
            log().debug(format!("创建剪贴板 owner 窗口失败(降级为无 owner): {e}"));
            HWND(ptr::null_mut())
        }
    }
}

/// owner 窗口的消息过程：只拦 `WM_DESTROY`，其余交给 `DefWindowProc`。
///
/// ⚠ 这个函数会在 `CreateWindowExW` / `DestroyWindow` 内部被**同步**回调，
/// 所以里面绝不能去锁 `OWNER`（调用方正握着）。
unsafe extern "system" fn owner_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DESTROY && !OWNER_DESTROYING.load(Ordering::SeqCst) {
        // 窗口销毁时 Windows 会连带清空剪贴板 —— 先把所有权转给 NULL，内容留住。
        release_ownership_global();
    }

    // SAFETY: 参数原样来自系统，转给默认处理。
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// C 字符串（宽字符 + NUL 结尾）。
fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
