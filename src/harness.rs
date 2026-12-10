//! Harness profiles: everything tincan knows about one agent CLI, as data.
//! Built-ins cover claude, codex and grok; a JSON file adds or overrides profiles
//! (`$TINCAN_HARNESSES`, else `~/.config/tincan/harnesses.json`), so a new harness —
//! opencode on OpenRouter, goose, aider — needs no code change.

use crate::identity::SafeName;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub name: SafeName,
    /// Executable-name prefixes that identify the harness process when walking up the tree.
    pub process_names: Vec<String>,
    /// Env vars holding the harness's session id, first match wins.
    pub session_env: Vec<String>,
    /// Env vars that mark "running inside this harness" when the process walk is blocked (sandboxes).
    pub marker_env: Vec<String>,
    /// Screen text shown while a turn is running; terminal wake drivers don't type over it.
    pub busy_text: Option<String>,
    /// Settings file (relative to the project) for Claude-Code-style command hooks; None = no hooks.
    pub hooks_file: Option<String>,
    /// argv that starts a quick headless session to answer mail sent to this harness's name
    /// while none is running. Placeholders: {prompt} {team} {store} {workspace} {role} {sender}
    /// {message_id}.
    pub launch: Option<Vec<String>>,
    /// Additional environment variables explicitly passed to a launched session. The default
    /// launch environment contains only paths, locale, and platform runtime variables.
    pub pass_env: Vec<String>,
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

pub fn builtins() -> Vec<Profile> {
    vec![
        Profile {
            name: SafeName::parse("claude").expect("built-in harness name"),
            process_names: strs(&["claude"]),
            session_env: strs(&["CLAUDE_CODE_SESSION_ID"]),
            marker_env: strs(&["CLAUDECODE"]),
            busy_text: Some("esc to interrupt".into()),
            hooks_file: Some(".claude/settings.local.json".into()),
            // A launched Claude is driven by another agent's messages, not by the user, so it gets
            // edits plus a fixed list of local commands: the non-privileged tincan operations,
            // read-only and local git, build and test. Nothing that reaches the network or leaves
            // the repo (no git push, curl, rm -rf); anything else is denied. Widen it per machine
            // with `launch` in harnesses.json.
            launch: Some(strs(&[
                "claude",
                "-p",
                "{prompt}",
                "--permission-mode",
                "acceptEdits",
                "--allowedTools",
                "Bash(tincan inbox:*)",
                "Bash(tincan reply:*)",
                "Bash(tincan send:*)",
                "Bash(tincan wait:*)",
                "Bash(tincan ack:*)",
                "Bash(tincan whoami:*)",
                "Bash(tincan peers:*)",
                "Bash(tincan unregister:*)",
                "Bash(git status:*)",
                "Bash(git diff:*)",
                "Bash(git log:*)",
                "Bash(git show:*)",
                "Bash(git add:*)",
                "Bash(git commit:*)",
                "Bash(cargo build:*)",
                "Bash(cargo check:*)",
                "Bash(cargo test:*)",
                "Bash(cargo clippy:*)",
                "Bash(cargo fmt:*)",
                "Bash(npm test:*)",
                "Bash(pnpm test:*)",
                "Bash(pytest:*)",
                "Bash(go test:*)",
            ])),
            pass_env: vec![],
        },
        Profile {
            name: SafeName::parse("codex").expect("built-in harness name"),
            process_names: strs(&["codex"]),
            session_env: strs(&["CODEX_SESSION_ID", "CODEX_THREAD_ID"]),
            marker_env: strs(&["CODEX_THREAD_ID", "CODEX_SANDBOX"]),
            busy_text: Some("esc to interrupt".into()),
            hooks_file: Some(".codex/hooks.json".into()),
            // workspace-write: the team store lives in the repo, and tincan must write to it.
            launch: Some(strs(&[
                "codex",
                "exec",
                "--skip-git-repo-check",
                "-s",
                "workspace-write",
                "-C",
                "{workspace}",
                "--add-dir",
                "{store}",
                "{prompt}",
            ])),
            pass_env: vec![],
        },
        Profile {
            name: SafeName::parse("grok").expect("built-in harness name"),
            process_names: strs(&["grok"]),
            session_env: strs(&["GROK_SESSION_ID"]),
            marker_env: strs(&["GROK_SESSION_ID"]),
            busy_text: Some("[stop]".into()),
            hooks_file: Some(".grok/hooks/tincan.json".into()),
            launch: Some(strs(&["grok", "-p", "{prompt}"])),
            pass_env: vec![],
        },
    ]
}

/// Built-ins merged with the user file; a user profile with a built-in's name replaces it.
/// Marker env is checked in list order, so user profiles go first: a nested harness wins.
pub fn load() -> Vec<Profile> {
    load_with_errors().0
}

pub fn load_with_errors() -> (Vec<Profile>, Vec<String>) {
    let (mut out, errors) = user_profiles();
    for b in builtins() {
        if !out.iter().any(|p| p.name == b.name) {
            out.push(b);
        }
    }
    (out, errors)
}

/// Home is HOME, else USERPROFILE (Windows).
pub fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(std::path::PathBuf::from)
}

/// `~/.config/tincan/<name>` on every OS.
pub fn config_file(name: &str) -> Option<std::path::PathBuf> {
    home().map(|h| h.join(".config").join("tincan").join(name))
}

/// Read an optional JSON config file from `env_var` (if set and non-empty) or `~/.config/tincan/<default_name>`.
/// A missing default file is `Ok(None)`; any I/O error on an explicitly configured path or non-NotFound
/// error on the default path is returned as an error string.
pub fn read_optional_config(
    env_var: Option<&str>,
    default_name: &str,
) -> Result<Option<(std::path::PathBuf, String)>, String> {
    let configured = env_var.and_then(|name| std::env::var_os(name).filter(|v| !v.is_empty()));
    let path = configured
        .clone()
        .map(std::path::PathBuf::from)
        .or_else(|| config_file(default_name));
    let Some(path) = path else {
        return Ok(None);
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some((path, text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && configured.is_none() => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Parse an optional JSON string field: missing or `null` -> `Ok(None)`, non-string -> `Err`.
pub fn optional_str(v: &Value, key: &str) -> Result<Option<String>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{key:?} must be a string")),
    }
}

pub fn find(name: &str) -> Option<Profile> {
    load().into_iter().find(|p| p.name == name)
}

fn user_profiles() -> (Vec<Profile>, Vec<String>) {
    let (path, text) = match read_optional_config(Some("TINCAN_HARNESSES"), "harnesses.json") {
        Ok(Some(pair)) => pair,
        Ok(None) => return (vec![], vec![]),
        Err(e) => return (vec![], vec![e]),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(items)) => {
            let mut profiles = vec![];
            let mut errors = vec![];
            for item in &items {
                match parse(item) {
                    Ok(profile) => profiles.push(profile),
                    Err(e) => errors.push(format!("{}: {e}", path.display())),
                }
            }
            (profiles, errors)
        }
        Ok(_) => (
            vec![],
            vec![format!("{}: expected a JSON array", path.display())],
        ),
        Err(e) => (vec![], vec![format!("{}: {e}", path.display())]),
    }
}

/// `{"name": "opencode", "process_names": ["opencode"], "session_env": [...], "marker_env": [...],
///   "busy_text": "esc to interrupt", "hooks_file": null,
///   "launch": ["opencode", "run", "--dir", "{workspace}", "{prompt}"],
///   "pass_env": ["OPENROUTER_API_KEY"]}`
/// — only `name` is required.
fn parse(v: &Value) -> Result<Profile, String> {
    let list = |key: &str| -> Result<Vec<String>, String> {
        let Some(value) = v.get(key) else {
            return Ok(vec![]);
        };
        let items = value
            .as_array()
            .ok_or_else(|| format!("{key:?} must be an array of strings"))?;
        items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("{key:?} must contain only strings"))
            })
            .collect()
    };
    let raw_name = v
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "harness needs a non-empty \"name\"".to_string())?;
    let name = SafeName::parse(raw_name).map_err(|e| format!("invalid harness name {e}"))?;
    let mut process_names = list("process_names")?;
    if process_names.is_empty() {
        process_names.push(name.as_str().to_string());
    }
    let launch = match v.get("launch") {
        None | Some(Value::Null) => None,
        Some(_) => Some(list("launch")?).filter(|items| !items.is_empty()),
    };
    Ok(Profile {
        process_names,
        session_env: list("session_env")?,
        marker_env: list("marker_env")?,
        busy_text: optional_str(v, "busy_text")?,
        hooks_file: optional_str(v, "hooks_file")?,
        launch,
        pass_env: list("pass_env")?,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_defaults_process_name_to_harness_name() {
        let p = parse(&json!({"name": "opencode"})).unwrap();
        assert_eq!(p.process_names, vec!["opencode"]);
        assert!(p.hooks_file.is_none());
        assert!(p.pass_env.is_empty());
    }

    #[test]
    fn parse_explicit_launch_environment() {
        let p = parse(&json!({"name": "opencode", "pass_env": ["OPENROUTER_API_KEY"]})).unwrap();
        assert_eq!(p.pass_env, vec!["OPENROUTER_API_KEY"]);
    }

    #[test]
    fn parse_requires_name() {
        assert!(parse(&json!({"process_names": ["x"]})).is_err());
        assert!(parse(&json!({"name": ""})).is_err());
        assert!(parse(&json!({"name": "a".repeat(65)})).is_err());
        assert!(parse(&json!({"name": "../../escape"})).is_err());
    }

    #[test]
    fn parse_rejects_non_string_optional_fields() {
        assert!(parse(&json!({"name": "opencode", "busy_text": 123})).is_err());
        assert!(parse(&json!({"name": "opencode", "hooks_file": true})).is_err());
        assert!(parse(&json!({"name": "opencode", "busy_text": null, "hooks_file": null})).is_ok());
    }
}
