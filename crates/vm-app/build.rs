//! 把应用图标嵌进 `voice-mikon.exe`。
//!
//! 不嵌的话 Windows 会给 exe 套一个默认图标 —— 任务管理器 / 资源管理器 /
//! 快捷方式里都认不出是哪个程序。
//!
//! ⚠ 图标是 TYPE-MOON 的 IP，**不可商用**（见仓库根 `NOTICE.md`）。
//! 历史上这个位置放的是本项目自绘的麦克风图标（公共领域），要商用请换回去。

fn main() {
    // 只在图标变化时重跑（否则每次 build 都重编资源）。
    println!("cargo:rerun-if-changed=resources/app.ico");
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("resources/app.ico");

        // 嵌入失败不该拖垮整个构建：没有 rc.exe / 图标损坏时，exe 退化成默认图标，
        // 程序照常能用。失败原因打成 cargo warning，让它在构建输出里看得见。
        if let Err(error) = res.compile() {
            println!("cargo:warning=应用图标嵌入失败（{error}）：exe 将使用默认图标");
        }
    }
}
