//! 命令行参数。
//!
//! 翻译自 `VoiceMikonCSharp.App/AppOptions.cs`。

/// 命令行参数。
#[derive(Clone, Debug, PartialEq)]
pub struct AppOptions {
    /// 无头模式（**自检**）：不启动常驻服务，只装配 core，
    /// 等引擎就绪后干净退出。超时非 0。
    pub headless: bool,

    /// 等待引擎加载完成的秒数上限（默认 300）。
    pub timeout_seconds: f64,

    /// 后端覆盖（`local` / `minimax`）；`None` = 用配置里的。
    pub backend: Option<String>,

    /// 配置文件路径覆盖；`None` = 用 `data/config.json`。
    pub config_path: Option<String>,

    /// **测试用**回放模式：拿这个 WAV 文件代替麦克风；`None` = 用真麦克风。
    ///
    /// 夜里跑自动化测试不能占用户的麦克风（人在睡觉，环境里也录不到内容），
    /// 但要验"文字条真的显示出来"就必须有预览文本 —— 预览文本要靠识别后端对
    /// 真实音频出字。传了它，装配层改用 `FileReplayRecorder` 按**真实时序**
    /// 把文件喂进 Core。
    pub replay_path: Option<String>,

    /// 禁用面板 WebView2 的 GPU 硬件加速。**默认 true**（关掉）；`--enable-gpu` 回滚。
    ///
    /// ⚠ 这是 **WebView2** 的开关，只影响设置面板；覆盖层是原生 Direct2D，不受影响。
    pub disable_gpu: bool,

    /// 本地后端走 mock 模式（不加载真模型）。
    ///
    /// 自检 / 测试不能加载真模型 —— 一来用户的 voice-mikon 正占着显存，
    /// 二来真模型加载要几十秒。mock 模式只起一个空壳子进程，`load` 立刻返回 ready。
    pub mock: bool,

    /// 原始命令行参数（逐字保留）。
    ///
    /// 托盘「重启」要"带着同样的参数再起一个" —— 解析过的开关再拼回去容易漏，
    /// 所以这里留一份原样。
    pub raw_args: Vec<String>,
}

impl Default for AppOptions {
    fn default() -> Self {
        Self {
            headless: false,
            timeout_seconds: 300.0,
            backend: None,
            config_path: None,
            replay_path: None,
            disable_gpu: true,
            mock: false,
            raw_args: Vec::new(),
        }
    }
}

impl AppOptions {
    /// 解析命令行。
    ///
    /// 两种写法都认：`--timeout 30`（空格分隔）与 `--timeout=30`（等号分隔，
    /// 省得跟引号打架）。
    ///
    /// 未知参数**照旧忽略、不报错**（对齐 Python 的 `parse_known_args`：
    /// 老命令行没有参数语义，别为了新开关把老习惯破了）。
    pub fn parse<S: AsRef<str>>(args: &[S]) -> Self {
        let source: Vec<String> = args.iter().map(|s| s.as_ref().to_string()).collect();
        let mut options = Self { raw_args: source.clone(), ..Self::default() };

        let mut i = 0;
        while i < source.len() {
            let arg = source[i].clone();
            let mut key = arg.clone();
            let mut value: Option<String> = None;

            if let Some(eq) = arg.find('=') {
                if eq > 0 {
                    key = arg[..eq].to_string();
                    value = Some(arg[eq + 1..].to_string());
                }
            } else if Self::needs_value(&key) && i + 1 < source.len() {
                // 空格分隔：值在下一个参数里
                i += 1;
                value = Some(source[i].clone());
            }

            match key.as_str() {
                "--headless" => options.headless = true,

                "--timeout" => {
                    if let Some(v) = value.as_deref() {
                        if let Ok(seconds) = v.trim().parse::<f64>() {
                            options.timeout_seconds = seconds;
                        }
                    }
                }

                "--backend" => {
                    if let Some(v) = value.as_deref() {
                        let trimmed = v.trim();
                        if !trimmed.is_empty() {
                            options.backend = Some(trimmed.to_ascii_lowercase());
                        }
                    }
                }

                "--config" => {
                    if let Some(v) = value.as_deref() {
                        if !v.trim().is_empty() {
                            options.config_path = Some(v.to_string());
                        }
                    }
                }

                "--replay" => {
                    if let Some(v) = value.as_deref() {
                        if !v.trim().is_empty() {
                            options.replay_path = Some(v.to_string());
                        }
                    }
                }

                "--mock" => options.mock = true,

                "--disable-gpu" => options.disable_gpu = true,

                "--enable-gpu" => {
                    // 回滚开关：默认已经关掉 GPU 加速；动画卡顿 / 渲染异常时加这个参数恢复。
                    options.disable_gpu = false;
                }

                // 不认识的参数忽略（Python 的 parse_known_args 同款）
                _ => {}
            }

            i += 1;
        }

        options
    }

    /// 这些开关的值在下一个参数里（而不是紧跟的等号后）。
    fn needs_value(key: &str) -> bool {
        matches!(key, "--timeout" | "--backend" | "--config" | "--replay")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 默认值() {
        let o = AppOptions::parse::<String>(&[]);
        assert!(!o.headless);
        assert_eq!(o.timeout_seconds, 300.0);
        assert!(o.disable_gpu);
        assert!(!o.mock);
    }

    #[test]
    fn 空格与等号两种写法都认() {
        let a = AppOptions::parse(&["--timeout", "30"]);
        let b = AppOptions::parse(&["--timeout=30"]);
        assert_eq!(a.timeout_seconds, 30.0);
        assert_eq!(b.timeout_seconds, 30.0);
    }

    #[test]
    fn 未知参数忽略不报错() {
        let o = AppOptions::parse(&["--headless", "--完全不认识", "--mock"]);
        assert!(o.headless);
        assert!(o.mock);
    }

    #[test]
    fn backend_归一化到小写() {
        let o = AppOptions::parse(&["--backend", "MiniMax"]);
        assert_eq!(o.backend.as_deref(), Some("minimax"));
    }

    #[test]
    fn enable_gpu_回滚默认() {
        let o = AppOptions::parse(&["--enable-gpu"]);
        assert!(!o.disable_gpu);
    }

    #[test]
    fn raw_args_逐字保留() {
        let args = ["--headless", "--timeout=5"];
        let o = AppOptions::parse(&args);
        assert_eq!(o.raw_args, vec!["--headless".to_string(), "--timeout=5".to_string()]);
    }
}
