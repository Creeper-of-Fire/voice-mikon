//! 全部可配置项。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Config.cs`。
//!
//! ⚠ **JSON 字段名与 Python / C# 版逐字一致**（`hotkey` / `model_root` /
//! `save_recordings` …）—— 用户现有的 `data/config.json` 直接能用。
//!
//! ⚠ **`save()` 不把绝对路径烧进 json**：日志路径永远派生自数据目录
//! （`Paths::log_path()`，可用 `VOICE_MIKON_LOG` 覆盖），不是配置项。
//! 曾经允许配置日志文件，结果 `save()` 把当时的绝对路径烧进配置文件，
//! 项目目录一改名日志就写到旧位置去了。

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};

use voice_mikon_utils::{get_logger, Paths};

/// 悬浮球的位置记忆。
///
/// 球的**显示形态**归 `ui_mode` 管（合并后那是唯一开关）；
/// 这里只剩**位置** —— 拖球松手后记下相对工作区的偏移和所在显示器，重启后还原。
/// `ui_mode` 不是 orb 时这份记忆只是躺着，等哪天切回来再用。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrbConfig {
    /// `"dx,dy"`，相对所在工作区左上角的逻辑像素偏移。
    pub geometry: String,
    /// 显示器设备名（如 `\\.\DISPLAY1`）：还原时先找那块屏，找不到就退回当前屏。
    pub monitor: String,
}

/// 全部可配置项。
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    // ---- 热键与模型
    pub hotkey: String,
    /// 可选 `0.6B` / `1.7B`。
    pub model: String,
    /// 本地 Qwen3-ASR 权重所在的根目录。
    ///
    /// 默认空 = 不指给任何人本机路径：本地后端必须显式配置，缺权重时
    /// 明确报错指路，**绝不静默联网下载**。
    pub model_root: String,

    // ---- 识别后端（本地 / 网络，互斥）
    pub backend: String,
    /// 网络后端的模型名（国内站 api.minimax.cn；海外站改成 api.minimax.io）。
    pub minimax_model: String,
    pub minimax_base_url: String,

    // ---- 音频
    /// `None` = 自动挑选。
    pub input_device: Option<i64>,
    /// 自动挑选麦克风时优先匹配这些名称子串。
    pub device_hints: Vec<String>,
    /// ASR 模型要求的采样率；重采样由引擎内部完成。
    pub sample_rate: i64,
    pub max_duration: f64,
    /// 每轮录音结束后把原始音频存成 WAV（调试用）。
    ///
    /// 默认开：出问题时需要**同一段真实录音**反复回放定位，光看日志不够。
    pub save_recordings: bool,

    // ---- 识别
    /// `None` = 自动检测语种。
    pub language: Option<String>,
    pub hotwords: Vec<String>,

    // ---- 预览断句
    /// 预览层用什么判定"这一帧是不是人声"。**只影响预览**：
    /// 最终识别永远是把整段音频直送引擎，不加任何本地预判。
    pub preview_vad: String,

    // ---- 文本注入
    /// 粘贴成功后要不要把原剪贴板内容还回去。
    ///
    /// * `true` 还回去（默认）：借板用完还原。代价是**多一次写入** —— 那次写入
    ///   带着我们的 owner 窗口，剪贴板管理器会把"原内容"这条记录的来源标成我们，
    ///   原本的来源（chrome/word…）就被冲掉了。
    /// * `false` 不还：识别文本一直留在剪贴板里，随时能复制走；也不会有还原
    ///   那次写入污染来源。
    pub restore_clipboard: bool,
    pub trailing_space: bool,

    // ---- 界面
    /// 面板位置记忆：`"dx,dy,w,h"`。
    ///
    /// dx/dy 是**相对所在显示器工作区的逻辑偏移**（不是绝对坐标）—— 与悬浮球的
    /// `orb.geometry` 同一套约定。绝对坐标在多块缩放率不同的屏上是没意义的：
    /// 同一个"绝对位置"换一块缩放率不同的屏就跑到别的地方去了。
    pub panel_geometry: String,
    /// 记住面板位置时它所在的那块显示器（设备名）。
    pub panel_monitor: String,
    /// 面板启动时是否显示（默认不常驻，托盘打开）。
    pub panel_visible: bool,
    pub show_tray: bool,
    /// `auto`（跟随系统）/ `light`（白天）/ `dark`（黑夜）。
    pub theme: String,
    /// 界面形态四档（见 [`Config::UI_MODES`]）。默认 `orb`（球常驻）。
    pub ui_mode: String,
    /// 录音时要不要显示实时预览文字条。
    pub show_preview: bool,
    /// 悬浮球的位置记忆。
    pub orb: OrbConfig,

    // ---- 其它
    // ⚠ log_file **不是配置项**：日志路径永远派生自 data/（Paths::log_path()），
    //   可用环境变量 VOICE_MIKON_LOG 覆盖。
    pub log_level: String,
}

impl Config {
    /// 主题档位：auto 跟随系统 / light 强制白天 / dark 强制黑夜。
    /// 面板和胶囊共用这一套 —— 面板改了，胶囊跟着换。
    pub const THEME_MODES: [&'static str; 3] = ["auto", "light", "dark"];

    /// 界面形态四档（悬浮球开关 × 待机策略合并后的单一维度，用户拍板）：
    /// * `orb` 悬浮球常驻
    /// * `resident` 无球，窗口常驻
    /// * `on_demand` 按需：**存意图、不存现实** —— 运行期按 resident 行为执行
    /// * `headless` 无界面：只能改 config 手动开启（重启生效）
    pub const UI_MODES: [&'static str; 4] = ["orb", "resident", "on_demand", "headless"];

    /// 识别后端（互斥，同一时刻只留一个）。
    /// API Key **不进配置文件** —— 环境变量 `MINIMAX_API_KEY` 优先，
    /// `data/.env` 文件兜底。
    pub const ASR_BACKENDS: [&'static str; 2] = ["local", "minimax"];

    /// 预览断句用哪种"人声判定层"（只影响**预览**的切句，不影响最终识别）：
    /// * `silero` Silero VAD 神经网络判定（默认）
    /// * `energy` 能量域判定（底噪估计 + 滞回门）—— Silero 不可用时的降级路径
    pub const PREVIEW_VAD_MODES: [&'static str; 2] = ["silero", "energy"];

    /// 退役的后端名 → 回退到哪个。
    ///
    /// 为什么留这张表而不是"直接崩掉"：老配置不该把程序搞死 —— 用户只是
    /// 升级了程序，配置还是老的。但也**不能静默**：回退时发一条 warning。
    pub fn legacy_backend_alias(name: &str) -> Option<&'static str> {
        match name {
            "dashscope" => Some("local"),
            _ => None,
        }
    }

    /// 内置默认值。
    ///
    /// ⚠ **热键默认是 `ctrl+alt+v`，不是 C# 版的 `ctrl+alt+space`** ——
    /// 两条线（master 的 C# 版 / 本 rust 版）会同时跑，同一个热键后注册的那个
    /// 会失败。要同时开，先给其中一个改 `data/config.json` 的 `hotkey`。
    pub fn defaults() -> Self {
        Self {
            hotkey: "ctrl+alt+v".to_string(),
            model: "0.6B".to_string(),
            model_root: String::new(),
            // 默认走**远程**后端（用户拍板）：本地后端要求 `model_root` 指到已下载的
            // Qwen3-ASR 权重，没配就每次启动都报错指路；把默认设成远程，
            // 装完就能用，不会总被"没下载模型"提醒。要用本地模型再显式切过去。
            backend: "minimax".to_string(),
            minimax_model: "asr-1.0".to_string(),
            minimax_base_url: "https://api.minimax.cn".to_string(),
            input_device: None,
            device_hints: vec!["USB".to_string()],
            sample_rate: 16000,
            max_duration: 120.0,
            save_recordings: true,
            language: None,
            hotwords: Vec::new(),
            preview_vad: "silero".to_string(),
            restore_clipboard: true,
            trailing_space: true,
            panel_geometry: String::new(),
            panel_monitor: String::new(),
            panel_visible: false,
            show_tray: true,
            theme: "auto".to_string(),
            ui_mode: "orb".to_string(),
            show_preview: true,
            orb: OrbConfig::default(),
            log_level: "INFO".to_string(),
        }
    }

    /// 返回问题列表，空列表表示配置正常。
    pub fn validate(&self) -> Vec<String> {
        let mut issues = Vec::new();

        if self.model != "0.6B" && self.model != "1.7B" {
            issues.push(format!("model 只能是 0.6B 或 1.7B,当前 '{}'", self.model));
        }
        if !Self::ASR_BACKENDS.contains(&self.backend.as_str()) {
            issues.push(format!(
                "backend 只能是 {} ,当前 '{}'",
                Self::ASR_BACKENDS.join(" / "),
                self.backend
            ));
        }
        if self.sample_rate <= 0 {
            issues.push("sample_rate 必须为正数".to_string());
        }
        if !Self::PREVIEW_VAD_MODES.contains(&self.preview_vad.as_str()) {
            issues.push(format!(
                "preview_vad 只能是 {} ,当前 '{}'",
                Self::PREVIEW_VAD_MODES.join(" / "),
                self.preview_vad
            ));
        }
        if self.max_duration <= 0.0 {
            issues.push("max_duration 必须为正数".to_string());
        }
        if !Self::THEME_MODES.contains(&self.theme.as_str()) {
            issues.push(format!(
                "theme 只能是 {} ,当前 '{}'",
                Self::THEME_MODES.join(" / "),
                self.theme
            ));
        }
        if !Self::UI_MODES.contains(&self.ui_mode.as_str()) {
            issues.push(format!(
                "ui_mode 只能是 {} ,当前 '{}'",
                Self::UI_MODES.join(" / "),
                self.ui_mode
            ));
        }

        issues
    }

    /// 序列化成"键 → 值"（顺序即字段顺序，写文件时更好读）。
    ///
    /// 键名是 Python / C# 版的原名（`hotkey` / `model_root` / …）。
    pub fn to_json_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("hotkey".into(), Value::from(self.hotkey.clone()));
        m.insert("model".into(), Value::from(self.model.clone()));
        m.insert("model_root".into(), Value::from(self.model_root.clone()));
        m.insert("backend".into(), Value::from(self.backend.clone()));
        m.insert("minimax_model".into(), Value::from(self.minimax_model.clone()));
        m.insert("minimax_base_url".into(), Value::from(self.minimax_base_url.clone()));
        m.insert("input_device".into(), opt_i64(self.input_device));
        m.insert("device_hints".into(), str_list(&self.device_hints));
        m.insert("sample_rate".into(), Value::from(self.sample_rate));
        m.insert("max_duration".into(), Value::from(self.max_duration));
        m.insert("save_recordings".into(), Value::from(self.save_recordings));
        m.insert("language".into(), opt_str(self.language.as_deref()));
        m.insert("hotwords".into(), str_list(&self.hotwords));
        m.insert("preview_vad".into(), Value::from(self.preview_vad.clone()));
        m.insert("restore_clipboard".into(), Value::from(self.restore_clipboard));
        m.insert("trailing_space".into(), Value::from(self.trailing_space));
        m.insert("panel_geometry".into(), Value::from(self.panel_geometry.clone()));
        m.insert("panel_monitor".into(), Value::from(self.panel_monitor.clone()));
        m.insert("panel_visible".into(), Value::from(self.panel_visible));
        m.insert("show_tray".into(), Value::from(self.show_tray));
        m.insert("theme".into(), Value::from(self.theme.clone()));
        m.insert("ui_mode".into(), Value::from(self.ui_mode.clone()));
        m.insert("show_preview".into(), Value::from(self.show_preview));

        let mut orb = Map::new();
        orb.insert("geometry".into(), Value::from(self.orb.geometry.clone()));
        orb.insert("monitor".into(), Value::from(self.orb.monitor.clone()));
        m.insert("orb".into(), Value::Object(orb));

        m.insert("log_level".into(), Value::from(self.log_level.clone()));

        Value::Object(m)
    }

    /// 从 JSON 值构造配置：**只接受已知字段，忽略未知键**。
    ///
    /// 未知键打一条 warning 但**不崩**（老配置文件不该把程序搞死）。
    /// 已知键的类型对不上时同样不崩：记一条 warning、用默认值顶上。
    /// 没出现的键保持内置默认值。
    pub fn from_json_value(value: &Value) -> Self {
        let mut cfg = Self::defaults();
        let Some(obj) = value.as_object() else {
            if !value.is_null() {
                get_logger("config").warning("配置根不是对象(已忽略),使用默认值");
            }
            return cfg;
        };

        let mut unknown = Vec::new();
        for (key, val) in obj {
            match key.as_str() {
                "hotkey" => set_str(&mut cfg.hotkey, val, key),
                "model" => set_str(&mut cfg.model, val, key),
                "model_root" => set_str(&mut cfg.model_root, val, key),
                "backend" => set_str(&mut cfg.backend, val, key),
                "minimax_model" => set_str(&mut cfg.minimax_model, val, key),
                "minimax_base_url" => set_str(&mut cfg.minimax_base_url, val, key),
                "input_device" => cfg.input_device = read_nullable_int(val, key),
                "device_hints" => set_str_list(&mut cfg.device_hints, val, key),
                "sample_rate" => set_int(&mut cfg.sample_rate, val, key),
                "max_duration" => set_f64(&mut cfg.max_duration, val, key),
                "save_recordings" => set_bool(&mut cfg.save_recordings, val, key),
                "language" => cfg.language = read_nullable_string(val, key),
                "hotwords" => set_str_list(&mut cfg.hotwords, val, key),
                "preview_vad" => set_str(&mut cfg.preview_vad, val, key),
                "restore_clipboard" => set_bool(&mut cfg.restore_clipboard, val, key),
                "trailing_space" => set_bool(&mut cfg.trailing_space, val, key),
                "panel_geometry" => set_str(&mut cfg.panel_geometry, val, key),
                "panel_monitor" => set_str(&mut cfg.panel_monitor, val, key),
                "panel_visible" => set_bool(&mut cfg.panel_visible, val, key),
                "show_tray" => set_bool(&mut cfg.show_tray, val, key),
                "theme" => set_str(&mut cfg.theme, val, key),
                "ui_mode" => set_str(&mut cfg.ui_mode, val, key),
                "show_preview" => set_bool(&mut cfg.show_preview, val, key),
                "orb" => cfg.orb = read_orb(val, key),
                "log_level" => set_str(&mut cfg.log_level, val, key),
                other => unknown.push(other.to_string()),
            }
        }

        if !unknown.is_empty() {
            get_logger("config").warning(format!("配置含未知键(已忽略): {}", unknown.join(", ")));
        }

        cfg
    }

    /// 更新字段并忽略未知键（`orb` 传对象时整体替换）。
    pub fn update(&mut self, changes: &Value) {
        let Some(obj) = changes.as_object() else {
            return;
        };
        for (key, val) in obj {
            match key.as_str() {
                "hotkey" => set_str(&mut self.hotkey, val, key),
                "model" => set_str(&mut self.model, val, key),
                "model_root" => set_str(&mut self.model_root, val, key),
                "backend" => set_str(&mut self.backend, val, key),
                "minimax_model" => set_str(&mut self.minimax_model, val, key),
                "minimax_base_url" => set_str(&mut self.minimax_base_url, val, key),
                "input_device" => self.input_device = read_nullable_int(val, key),
                "device_hints" => set_str_list(&mut self.device_hints, val, key),
                "sample_rate" => set_int(&mut self.sample_rate, val, key),
                "max_duration" => set_f64(&mut self.max_duration, val, key),
                "save_recordings" => set_bool(&mut self.save_recordings, val, key),
                "language" => self.language = read_nullable_string(val, key),
                "hotwords" => set_str_list(&mut self.hotwords, val, key),
                "preview_vad" => set_str(&mut self.preview_vad, val, key),
                "restore_clipboard" => set_bool(&mut self.restore_clipboard, val, key),
                "trailing_space" => set_bool(&mut self.trailing_space, val, key),
                "panel_geometry" => set_str(&mut self.panel_geometry, val, key),
                "panel_monitor" => set_str(&mut self.panel_monitor, val, key),
                "panel_visible" => set_bool(&mut self.panel_visible, val, key),
                "show_tray" => set_bool(&mut self.show_tray, val, key),
                "theme" => set_str(&mut self.theme, val, key),
                "ui_mode" => set_str(&mut self.ui_mode, val, key),
                "show_preview" => set_bool(&mut self.show_preview, val, key),
                "orb" => self.orb = read_orb(val, key),
                "log_level" => set_str(&mut self.log_level, val, key),
                // 未知键忽略（对齐 Python / C# 的 update：只改已知字段）
                _ => {}
            }
        }
    }

    /// 保存配置到 `data/config.json`（默认路径见 `Paths::config_path()`）。
    pub fn save(&self, path: Option<&Path>) -> std::io::Result<()> {
        let target = path.map(Path::to_path_buf).unwrap_or_else(Paths::config_path);
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)?;
        }

        let text = serde_json::to_string_pretty(&self.to_json_value())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(target, text)
    }

    /// 加载配置。
    ///
    /// 优先级：显式参数 > `data/config.json` > 内置默认值。
    /// 读失败（文件坏了 / 读不到）→ warning + 回退默认值，**不崩**。
    /// 退役的后端值：回退 + **一条** warning（不崩，也不静默）。
    pub fn load(path: Option<&Path>) -> Self {
        Paths::ensure_dirs();
        let log = get_logger("config");

        let mut candidates = Vec::new();
        if let Some(p) = path {
            candidates.push(p.to_path_buf());
        }
        candidates.push(Paths::config_path());

        let mut cfg = Self::defaults();
        for cand in candidates {
            if !cand.is_file() {
                continue;
            }
            match std::fs::read_to_string(&cand) {
                Ok(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(value) => {
                        cfg = Self::from_json_value(&value);
                        log.debug(format!("配置来自 {}", cand.display()));
                        break;
                    }
                    Err(ex) => {
                        log.warning(format!("配置文件 {} 解析失败({ex}),回退默认值", cand.display()));
                    }
                },
                Err(ex) => {
                    log.warning(format!("配置文件 {} 读取失败({ex}),回退默认值", cand.display()));
                }
            }
        }

        Self::apply_legacy_backend_fallback(&mut cfg);
        cfg
    }

    /// 读术语表文件（一行一词，`#` 开头是注释，空行忽略）。文件不存在是正常情况。
    pub fn load_hotwords_file(path: Option<&Path>) -> Vec<String> {
        let target = path.map(Path::to_path_buf).unwrap_or_else(Paths::hotwords_path);
        let Ok(text) = std::fs::read_to_string(&target) else {
            return Vec::new();
        };

        let mut words = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for raw in text.split('\n') {
            let w = raw.trim();
            if w.is_empty() || w.starts_with('#') {
                continue;
            }
            if seen.insert(w.to_string()) {
                words.push(w.to_string());
            }
        }
        words
    }

    /// 当前实际使用的配置文件路径（用于「打开设置文件」菜单）。
    pub fn current_config_path() -> std::path::PathBuf {
        Paths::config_path()
    }

    /// 退役的后端值 → 回退 + 一条 warning。
    ///
    /// 单独暴露出来，是因为"读配置文件"和"处理退役值"是两件事：
    /// 配置也可能来自别处（面板改的、测试构造的），那两处同样要过这道回退。
    pub fn apply_legacy_backend_fallback(cfg: &mut Config) {
        let raw = cfg.backend.trim().to_ascii_lowercase();
        if raw.is_empty() {
            return;
        }
        if let Some(fallback) = Self::legacy_backend_alias(&raw) {
            cfg.backend = fallback.to_string();
            // **把退役的值写进日志** —— 用户得看见自己配的是哪个，才知道该改哪里。
            get_logger("config").warning(format!(
                "配置里的后端值已退役({raw}):已回退为 {fallback} —— 请把 backend 改成 \"local\" 或 \"minimax\""
            ));
        }
    }
}

// ------------------------------------------------------------ 读值小工具

fn opt_str(v: Option<&str>) -> Value {
    match v {
        Some(s) => Value::from(s),
        None => Value::Null,
    }
}

fn opt_i64(v: Option<i64>) -> Value {
    match v {
        Some(n) => Value::from(n),
        None => Value::Null,
    }
}

fn str_list(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| Value::from(s.as_str())).collect())
}

fn type_warn(key: &str, expected: &str) {
    get_logger("config").warning(format!("配置键 '{key}' 不是{expected}(已忽略),保留原值"));
}

fn set_str(target: &mut String, val: &Value, key: &str) {
    if let Some(s) = val.as_str() {
        *target = s.to_string();
    } else if !val.is_null() {
        type_warn(key, "字符串");
    }
}

fn read_nullable_string(val: &Value, key: &str) -> Option<String> {
    if val.is_null() {
        return None;
    }
    match val.as_str() {
        Some(s) => Some(s.to_string()),
        None => {
            type_warn(key, "字符串");
            None
        }
    }
}

fn read_nullable_int(val: &Value, key: &str) -> Option<i64> {
    if val.is_null() {
        return None;
    }
    match val.as_i64() {
        Some(n) => Some(n),
        None => {
            type_warn(key, "整数");
            None
        }
    }
}

fn set_int(target: &mut i64, val: &Value, key: &str) {
    match val.as_i64() {
        Some(n) => *target = n,
        None => type_warn(key, "整数"),
    }
}

fn set_f64(target: &mut f64, val: &Value, key: &str) {
    match val.as_f64() {
        Some(n) => *target = n,
        None => type_warn(key, "数字"),
    }
}

fn set_bool(target: &mut bool, val: &Value, key: &str) {
    match val.as_bool() {
        Some(b) => *target = b,
        None => type_warn(key, "布尔值"),
    }
}

fn set_str_list(target: &mut Vec<String>, val: &Value, key: &str) {
    let Some(arr) = val.as_array() else {
        type_warn(key, "字符串列表");
        return;
    };

    let mut list = Vec::with_capacity(arr.len());
    for item in arr {
        match item.as_str() {
            Some(s) => list.push(s.to_string()),
            None => {
                get_logger("config").warning(format!("配置键 '{key}' 含非字符串元素(已忽略该元素)"));
            }
        }
    }
    *target = list;
}

fn read_orb(val: &Value, key: &str) -> OrbConfig {
    let Some(obj) = val.as_object() else {
        get_logger("config").warning(format!("配置键 '{key}' 不是对象(已忽略),保留默认值"));
        return OrbConfig::default();
    };

    let mut orb = OrbConfig::default();
    let mut unknown = Vec::new();
    for (k, v) in obj {
        match k.as_str() {
            "geometry" => set_str(&mut orb.geometry, v, "orb.geometry"),
            "monitor" => set_str(&mut orb.monitor, v, "orb.monitor"),
            other => unknown.push(other.to_string()),
        }
    }

    if !unknown.is_empty() {
        get_logger("config")
            .warning(format!("配置键 'orb' 含未知子键(已忽略): {}", unknown.join(", ")));
    }

    orb
}

/// 供面板 / 调试用的键值快照（保持键序）。
pub fn config_as_map(cfg: &Config) -> BTreeMap<String, Value> {
    match cfg.to_json_value() {
        Value::Object(m) => m.into_iter().collect(),
        _ => BTreeMap::new(),
    }
}
