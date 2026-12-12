//! WebView2 消息桥（**纯逻辑**，可单测）：前端 → 宿主的消息解析、宿主 → 前端的调用脚本。
//!
//! 翻译自 `VoiceMikonCSharp.WebView/WebViewBridge.cs` 的 `BridgeMessage` / `Invoke`。
//!
//! 前端那层（`static/bridge.js`）把 `window.pywebview.api.*` 翻译成
//! `window.chrome.webview.postMessage({id, method, args})`，所以宿主收到的就是
//! `{"id":1,"method":"switch_model","args":["1.7B"]}` 这种形状 —— 与 C# 版逐字相同。

use serde_json::Value;

/// 前端 → 宿主的一条消息。
#[derive(Clone, Debug, PartialEq)]
pub struct BridgeMessage {
    /// 请求编号：有返回值的动作靠它回填前端的 Promise（面板的动作全都没有返回值，保留是为了与契约一致）。
    pub id: i64,
    /// 方法名（与 Python / C# 版的 `_PanelApi` 逐字一致）。
    pub method: String,
    /// 参数数组（位置参数）。
    pub args: Vec<Value>,
}

impl BridgeMessage {
    /// 解析前端发来的 JSON；解析不出来返回 `None`（宿主只记一行 debug，不崩）。
    pub fn parse(json: &str) -> Option<Self> {
        let trimmed = json.trim();
        if trimmed.is_empty() {
            return None;
        }

        let mut root: Value = serde_json::from_str(trimmed).ok()?;

        // 容错：前端若发的是 JSON **字符串**（老写法），再解一层才能拿到字段。
        if let Value::String(inner) = &root {
            root = serde_json::from_str(inner).ok()?;
        }

        let obj = root.as_object()?;
        let method = obj.get("method")?.as_str()?;
        if method.is_empty() {
            return None;
        }

        let id = obj.get("id").and_then(Value::as_i64).unwrap_or(0);
        let args = match obj.get("args") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };

        Some(Self { id, method: method.to_string(), args })
    }

    /// 取第 `index` 个参数并按字符串读（没有 / 不是字符串则返回空串）。
    pub fn arg_string(&self, index: usize) -> String {
        self.args.get(index).and_then(Value::as_str).unwrap_or_default().to_string()
    }

    /// 取第 `index` 个参数并按布尔读（没有 / 不是布尔则返回 false）。
    pub fn arg_bool(&self, index: usize) -> bool {
        self.args.get(index).and_then(Value::as_bool).unwrap_or(false)
    }

    /// 取第 `index` 个参数并按数字读（没有 / 不是数字则返回 0）。
    pub fn arg_f64(&self, index: usize) -> f64 {
        self.args.get(index).and_then(Value::as_f64).unwrap_or(0.0)
    }
}

/// 拼一段调用前端方法的脚本：`window.<target>.<method>(args...)`。
///
/// 参数各自序列化成 JSON 值后**作为 JS 字面量**拼进去 —— 所以每个参数必须自己成为一个
/// JSON 值（字符串带引号、数字不带）。整体再序列化一次是错的（那会把整段脚本变成一个字符串）。
/// 方法名只来自宿主这边的固定清单，不会有注入。
pub fn invoke_script(target: &str, method: &str, args: &[Value]) -> String {
    let mut script = String::new();
    script.push_str("(function(){try{ if(window.");
    script.push_str(target);
    script.push_str(" && typeof window.");
    script.push_str(target);
    script.push('.');
    script.push_str(method);
    script.push_str(" === 'function'){ window.");
    script.push_str(target);
    script.push('.');
    script.push_str(method);
    script.push('(');
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            script.push(',');
        }
        script.push_str(&arg.to_string());
    }
    script.push_str("); return true; } }catch(e){ return false; } return false;})()");
    script
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 解析_读到方法名与参数() {
        let message = BridgeMessage::parse(r#"{"id":3,"method":"switch_model","args":["1.7B"]}"#)
            .expect("能解析");
        assert_eq!(message.id, 3);
        assert_eq!(message.method, "switch_model");
        assert_eq!(message.arg_string(0), "1.7B");
    }

    #[test]
    fn 解析_字符串包一层也能解() {
        // 前端发的是 JSON 字符串（老写法）时再解一层。
        let inner = json!({"id": 1, "method": "ready", "args": []}).to_string();
        let wrapped = serde_json::to_string(&inner).expect("能序列化");
        let message = BridgeMessage::parse(&wrapped).expect("能解析");
        assert_eq!(message.method, "ready");
        assert!(message.args.is_empty());
    }

    #[test]
    fn 解析_缺字段按缺省给() {
        let message = BridgeMessage::parse(r#"{"method":"close_panel"}"#).expect("能解析");
        assert_eq!(message.id, 0);
        assert!(message.args.is_empty());
    }

    #[test]
    fn 解析_认不出来就返回_none() {
        for json in [
            "",
            "   ",
            "not json",
            "{}",
            r#"{"id":1,"args":[]}"#,
            r#"{"method":"","args":[]}"#,
            r#"{"method":123}"#,
            "[1,2,3]",
        ] {
            assert_eq!(BridgeMessage::parse(json), None, "{json:?}");
        }
    }

    #[test]
    fn 参数按类型读_缺参数给缺省() {
        let message = BridgeMessage::parse(
            r#"{"method":"x","args":["s",true,12.5,"not-bool",0]}"#,
        )
        .expect("能解析");

        assert_eq!(message.arg_string(0), "s");
        assert!(message.arg_bool(1));
        assert_eq!(message.arg_f64(2), 12.5);
        // 类型不对 / 越界一律给缺省，不 panic。
        assert_eq!(message.arg_string(1), "");
        assert!(!message.arg_bool(3));
        assert_eq!(message.arg_f64(3), 0.0);
        assert_eq!(message.arg_string(9), "");
        assert!(!message.arg_bool(9));
        assert_eq!(message.arg_f64(9), 0.0);
    }

    #[test]
    fn 调用脚本_与_c_版逐字同形() {
        let script = invoke_script("__panel", "setState", &[json!("idle")]);
        let expected = r#"(function(){try{ if(window.__panel && typeof window.__panel.setState === 'function'){ window.__panel.setState("idle"); return true; } }catch(e){ return false; } return false;})()"#;
        assert_eq!(script, expected);
    }

    #[test]
    fn 调用脚本_多参数逗号分隔且中文不转义() {
        let script = invoke_script("__panel", "setHealth", &[json!("failed"), json!("权重缺失")]);
        assert!(script.contains(r#"window.__panel.setHealth("failed","权重缺失");"#), "{script}");
    }
}
