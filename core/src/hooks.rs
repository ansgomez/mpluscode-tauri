//! Hook protocol between `mpluscode-hook` and the app, and the `claude --settings` JSON.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Largest hook payload accepted.
pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;

const WRITE_TOOLS: [&str; 4] = ["Edit", "MultiEdit", "Write", "NotebookEdit"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    PromptSubmitted { session_id: Option<String> },
    ToolUsed { name: String, paths: Vec<String>, ran_shell: bool, session_id: Option<String> },
    Stopped { session_id: Option<String> },
    /// Claude waits at its prompt (Notification `idle_prompt`).
    Idle { session_id: Option<String> },
}

/// Longest token line the server reads before it has checked the token.
pub const MAX_TOKEN_LINE: usize = 128;

/// A request is two lines: the token alone (at most `MAX_TOKEN_LINE` bytes, so the server
/// never buffers much for a client without the token), then this object as one JSON line.
/// One request, then one response line (`HookResponse`) per connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookRequest {
    pub event: String,
    pub payload: Value,
}

/// The bytes the helper sends: `<token>\n<request JSON>\n`.
pub fn encode_request(token: &str, req: &HookRequest) -> serde_json::Result<Vec<u8>> {
    let mut v = Vec::with_capacity(token.len() + 1);
    v.extend_from_slice(token.as_bytes());
    v.push(b'\n');
    serde_json::to_writer(&mut v, req)?;
    v.push(b'\n');
    Ok(v)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookResponse {
    pub context: Option<String>,
}

pub fn parse_hook(event: &str, payload: &Value) -> Option<HookEvent> {
    let session_id = payload.get("session_id").and_then(Value::as_str).map(String::from);
    match event {
        "UserPromptSubmit" => Some(HookEvent::PromptSubmitted { session_id }),
        "PostToolUse" => {
            let name = payload.get("tool_name")?.as_str()?.to_string();
            let mut paths = Vec::new();
            if WRITE_TOOLS.contains(&name.as_str()) {
                let input = payload.get("tool_input");
                let p = input
                    .and_then(|i| i.get("file_path"))
                    .and_then(Value::as_str)
                    .or_else(|| input.and_then(|i| i.get("notebook_path")).and_then(Value::as_str));
                if let Some(p) = p {
                    paths.push(p.to_string());
                }
            }
            let ran_shell = name == "Bash";
            Some(HookEvent::ToolUsed { name, paths, ran_shell, session_id })
        }
        "Stop" => Some(HookEvent::Stopped { session_id }),
        "Notification" => match payload.get("notification_type").and_then(Value::as_str) {
            Some(t) => (t == "idle_prompt").then_some(HookEvent::Idle { session_id }),
            None => {
                let m = payload.get("message").and_then(Value::as_str).unwrap_or("").to_lowercase();
                m.contains("waiting for your input").then_some(HookEvent::Idle { session_id })
            }
        },
        _ => None,
    }
}

/// Settings for `claude --settings <file>`; each hook command is `<hook_command> <EventName>`
/// (`hook_command` is inserted as given: the caller quotes it).
pub fn claude_settings_json(hook_command: &str) -> Value {
    let hook = |event: &str| json!({"type": "command", "command": format!("{hook_command} {event}")});
    json!({"hooks": {
        // Fires on fresh starts and on --resume: proves the hooks reach the app.
        "SessionStart": [{"hooks": [hook("SessionStart")]}],
        "UserPromptSubmit": [{"hooks": [hook("UserPromptSubmit")]}],
        "PostToolUse": [{"matcher": "*", "hooks": [hook("PostToolUse")]}],
        "Stop": [{"hooks": [hook("Stop")]}],
        "Notification": [{"hooks": [hook("Notification")]}],
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_stop_idle() {
        let p = json!({"session_id": "s1", "prompt": "hi"});
        assert_eq!(parse_hook("UserPromptSubmit", &p), Some(HookEvent::PromptSubmitted { session_id: Some("s1".into()) }));
        assert_eq!(parse_hook("Stop", &json!({})), Some(HookEvent::Stopped { session_id: None }));
        assert_eq!(
            parse_hook("Notification", &json!({"notification_type": "idle_prompt", "session_id": "s"})),
            Some(HookEvent::Idle { session_id: Some("s".into()) })
        );
        assert_eq!(parse_hook("Notification", &json!({"notification_type": "permission_prompt"})), None);
        assert_eq!(
            parse_hook("Notification", &json!({"message": "Claude is waiting for your input"})),
            Some(HookEvent::Idle { session_id: None })
        );
        assert_eq!(parse_hook("Notification", &json!({"message": "other"})), None);
    }

    #[test]
    fn tool_paths() {
        for tool in ["Edit", "Write", "MultiEdit"] {
            let p = json!({"tool_name": tool, "tool_input": {"file_path": "/a/b.md"}});
            assert_eq!(
                parse_hook("PostToolUse", &p),
                Some(HookEvent::ToolUsed { name: tool.into(), paths: vec!["/a/b.md".into()], ran_shell: false, session_id: None })
            );
        }
        let nb = json!({"tool_name": "NotebookEdit", "tool_input": {"notebook_path": "/a/n.ipynb"}});
        match parse_hook("PostToolUse", &nb) {
            Some(HookEvent::ToolUsed { paths, .. }) => assert_eq!(paths, vec!["/a/n.ipynb"]),
            o => panic!("{o:?}"),
        }
        let read = json!({"tool_name": "Read", "tool_input": {"file_path": "/a/b.md"}});
        match parse_hook("PostToolUse", &read) {
            Some(HookEvent::ToolUsed { paths, ran_shell, .. }) => assert!(paths.is_empty() && !ran_shell),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn bash_runs_shell_and_unknown_is_none() {
        let b = json!({"tool_name": "Bash", "tool_input": {"command": "ls"}});
        match parse_hook("PostToolUse", &b) {
            Some(HookEvent::ToolUsed { ran_shell, paths, .. }) => assert!(ran_shell && paths.is_empty()),
            o => panic!("{o:?}"),
        }
        assert_eq!(parse_hook("PostToolUse", &json!({})), None);
        assert_eq!(parse_hook("SessionStart", &json!({})), None);
    }

    #[test]
    fn settings_has_all_events() {
        let v = claude_settings_json("'/x y/hook'");
        let s = v.to_string();
        assert!(!s.contains("--dangerously"));
        for e in ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop", "Notification"] {
            let cmd = v["hooks"][e][0]["hooks"][0]["command"].as_str().unwrap();
            assert_eq!(cmd, format!("'/x y/hook' {e}"));
            assert_eq!(v["hooks"][e][0]["hooks"][0]["type"], "command");
        }
        assert_eq!(v["hooks"]["PostToolUse"][0]["matcher"], "*");
    }

    #[test]
    fn request_is_token_line_then_one_json_line() {
        let r = HookRequest { event: "Stop".into(), payload: json!({"a": "x\ny"}) };
        let bytes = encode_request("t0k", &r).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let lines: Vec<&str> = text.split_terminator('\n').collect();
        assert_eq!(lines.len(), 2, "{text:?}");
        assert_eq!(lines[0], "t0k");
        assert!(text.ends_with('\n'));
        assert_eq!(serde_json::from_str::<HookRequest>(lines[1]).unwrap(), r);
        // The app's tokens (32 hex digits) fit the token line.
        const _: () = assert!(32 < MAX_TOKEN_LINE);
        assert_eq!(serde_json::to_string(&HookResponse { context: None }).unwrap(), r#"{"context":null}"#);
    }
}
