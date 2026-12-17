//! Declarative ACP agent dialect profiles, proxy environment resolution,
//! and background subagent heuristics (inspired by stablyai/orca).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::db::Db;
use crate::models::AgentLaunch;

/// Declarative per-agent behavior profile so protocol/lifecycle tuning lives in
/// one place instead of scattered `if agent_type == "..."` checks.
#[derive(Debug, Clone, Copy)]
pub struct AcpDialect {
    #[allow(dead_code)]
    pub id: &'static str,
    /// Normal idle watchdog threshold (seconds) when no tool/subagent is active.
    pub idle_timeout_secs: u64,
    /// Short settle window (ms) after background subagents finish so late synthesis
    /// chunks are captured instead of dropped as stray updates.
    pub background_settle_ms: u64,
    /// Hard upper bound (seconds) waiting for background subagents after prompt return.
    pub max_background_wait_secs: u64,
    /// Optional `_meta` instruction envelope style for `session/new`.
    pub session_meta_style: Option<&'static str>,
}

pub fn dialect_for(agent_type: &str) -> AcpDialect {
    match agent_type {
        "pi" => AcpDialect {
            id: "pi",
            idle_timeout_secs: 180,
            background_settle_ms: 2000,
            max_background_wait_secs: 1800,
            session_meta_style: None,
        },
        "antigravity" => AcpDialect {
            id: "antigravity",
            idle_timeout_secs: 600,
            background_settle_ms: 2500,
            max_background_wait_secs: 1800,
            session_meta_style: Some("antigravity"),
        },
        "grok" => AcpDialect {
            id: "grok",
            idle_timeout_secs: 600,
            background_settle_ms: 2000,
            max_background_wait_secs: 1800,
            session_meta_style: Some("grok"),
        },
        _ => AcpDialect {
            id: "default",
            idle_timeout_secs: 600,
            background_settle_ms: 2000,
            max_background_wait_secs: 1800,
            session_meta_style: None,
        },
    }
}

/// Resolve the effective HTTP/SOCKS proxy URL for an ACP adapter launch.
///
/// Priority (backward compatible):
/// 1. `manual.proxy`: `"direct"` / `"none"` forces no proxy; non-empty URL uses it explicitly.
/// 2. Explicit proxy keys already in `manual.env` (`HTTP_PROXY`/`HTTPS_PROXY`/etc.): leave untouched.
/// 3. Global `network.proxy` ONLY when `network.acp_proxy_enabled == "1"` (default off so
///    existing installations keep their previous direct-connect behavior).
pub fn resolve_proxy_url(db: &Db, manual: &AgentLaunch) -> Option<String> {
    let per_agent = manual.proxy.trim();
    if per_agent.eq_ignore_ascii_case("direct") || per_agent.eq_ignore_ascii_case("none") {
        return None;
    }
    if !per_agent.is_empty() {
        return Some(per_agent.to_string());
    }
    let has_manual_env_proxy = manual.env.keys().any(|k| {
        k.eq_ignore_ascii_case("HTTP_PROXY")
            || k.eq_ignore_ascii_case("HTTPS_PROXY")
            || k.eq_ignore_ascii_case("ALL_PROXY")
    });
    if has_manual_env_proxy {
        return None;
    }
    let enabled = db
        .get_setting("network.acp_proxy_enabled")
        .ok()
        .flatten()
        .as_deref()
        == Some("1");
    if !enabled {
        return None;
    }
    db.get_setting("network.proxy")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Inject proxy env vars for an ACP child process while ALWAYS preserving localhost
/// bypasses (`NO_PROXY` / `no_proxy`) so the local ShiDrive MCP server
/// (`http://127.0.0.1:<port>/mcp`) is never routed through an external proxy.
pub fn apply_proxy_env(env: &mut BTreeMap<String, String>, proxy_url: Option<&str>) {
    if let Some(raw) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "http_proxy",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            env.insert(key.to_string(), raw.to_string());
        }
        // Node 22+ built-in fetch / undici requires NODE_USE_ENV_PROXY=1 to honor HTTP(S)_PROXY.
        env.entry("NODE_USE_ENV_PROXY".to_string())
            .or_insert_with(|| "1".to_string());
    }

    let any_proxy = proxy_url.is_some_and(|s| !s.trim().is_empty())
        || env.keys().any(|k| {
            k.eq_ignore_ascii_case("HTTP_PROXY")
                || k.eq_ignore_ascii_case("HTTPS_PROXY")
                || k.eq_ignore_ascii_case("ALL_PROXY")
        });
    if any_proxy {
        let merged = merge_no_proxy(
            env.get("NO_PROXY")
                .or_else(|| env.get("no_proxy"))
                .map(String::as_str),
        );
        env.insert("NO_PROXY".to_string(), merged.clone());
        env.insert("no_proxy".to_string(), merged);
    }
}

/// Merge mandatory localhost bypass entries into an existing `NO_PROXY` string.
pub fn merge_no_proxy(existing: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push_unique = |item: &str| {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            return;
        }
        if !parts.iter().any(|p| p.eq_ignore_ascii_case(trimmed)) {
            parts.push(trimmed.to_string());
        }
    };
    if let Some(cur) = existing {
        for p in cur.split(',') {
            push_unique(p);
        }
    } else if let Ok(sys) = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")) {
        for p in sys.split(',') {
            push_unique(p);
        }
    }
    for required in ["127.0.0.1", "localhost", "::1"] {
        push_unique(required);
    }
    parts.join(",")
}

/// Heuristic: does this `tool_call` / `tool_call_update` represent a background
/// task or subagent execution that should keep the turn open until it settles?
pub fn is_subagent_tool(update: &Value) -> bool {
    if let Some(meta) = update.get("_meta").and_then(Value::as_object) {
        for flag in ["background", "subagent", "isSubagent", "isBackground", "async"] {
            if meta.get(flag).and_then(Value::as_bool) == Some(true) {
                return true;
            }
        }
        if meta.get("agentId").is_some() || meta.get("subagentId").is_some() {
            return true;
        }
    }
    if let Some(kind) = update.get("kind").and_then(Value::as_str) {
        let k = kind.to_ascii_lowercase();
        if matches!(k.as_str(), "agent" | "subagent" | "task" | "delegate" | "background") {
            return true;
        }
    }
    if let Some(input) = update.get("rawInput").and_then(Value::as_object) {
        for flag in ["run_in_background", "background", "is_background", "async"] {
            if input.get(flag).and_then(Value::as_bool) == Some(true) {
                return true;
            }
        }
        if input
            .get("subagent_type")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    if let Some(title) = update.get("title").and_then(Value::as_str) {
        let t = title.to_ascii_lowercase();
        if t.contains("subagent")
            || t.contains("invoke_subagent")
            || t.contains("background agent")
            || t.contains("background task")
            || title.contains("子智能体")
            || title.contains("后台任务")
        {
            return true;
        }
    }
    false
}

/// Check if a `session/prompt` response explicitly signals running background
/// tasks / subagents that have not finished yet.
pub fn prompt_indicates_background(resp: &Value) -> bool {
    if let Some(reason) = resp.get("stopReason").and_then(Value::as_str) {
        let r = reason.to_ascii_lowercase();
        if matches!(
            r.as_str(),
            "background" | "subagent_running" | "waiting_subagents" | "pending_background"
        ) {
            return true;
        }
    }
    if let Some(meta) = resp.get("_meta").and_then(Value::as_object) {
        for flag in [
            "backgroundTasksRunning",
            "hasActiveSubagents",
            "subagentsRunning",
            "backgroundRunning",
        ] {
            if meta.get(flag).and_then(Value::as_bool) == Some(true) {
                return true;
            }
        }
        for count_key in ["activeSubagents", "backgroundTasks", "background_tasks"] {
            if meta.get(count_key).and_then(Value::as_u64).is_some_and(|n| n > 0) {
                return true;
            }
        }
    }
    false
}

/// Build optional `session/new` `_meta` instruction envelope for dialects that
/// support native system-prompt / rules channels (instead of relying solely on
/// prompt suffix injection).
pub fn session_new_meta(agent_type: &str, instructions: &str) -> Option<serde_json::Map<String, Value>> {
    let style = dialect_for(agent_type).session_meta_style?;
    let text = instructions.trim();
    if text.is_empty() {
        return None;
    }
    let mut map = serde_json::Map::new();
    match style {
        "antigravity" => {
            map.insert(
                "antigravity".to_string(),
                serde_json::json!({
                    "systemPrompt": { "append": text }
                }),
            );
            Some(map)
        }
        "grok" => {
            map.insert("rules".to_string(), serde_json::json!([text]));
            Some(map)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn proxy_injection_always_excludes_localhost() {
        let mut env = BTreeMap::new();
        apply_proxy_env(&mut env, Some("http://127.0.0.1:7890"));
        assert_eq!(env.get("HTTP_PROXY").map(String::as_str), Some("http://127.0.0.1:7890"));
        assert_eq!(env.get("HTTPS_PROXY").map(String::as_str), Some("http://127.0.0.1:7890"));
        assert_eq!(env.get("NODE_USE_ENV_PROXY").map(String::as_str), Some("1"));
        let np = env.get("NO_PROXY").unwrap();
        assert!(np.contains("127.0.0.1") && np.contains("localhost") && np.contains("::1"));
    }

    #[test]
    fn manual_env_proxy_still_adds_localhost_no_proxy() {
        let mut env = BTreeMap::from([
            ("HTTPS_PROXY".to_string(), "http://127.0.0.1:10809".to_string()),
            ("NO_PROXY".to_string(), "internal.corp".to_string()),
        ]);
        apply_proxy_env(&mut env, None);
        let np = env.get("NO_PROXY").unwrap();
        assert!(np.contains("internal.corp"));
        assert!(np.contains("127.0.0.1"));
        assert!(np.contains("localhost"));
    }

    #[test]
    fn resolve_proxy_respects_direct_and_global_toggle() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        db.set_setting("network.proxy", "http://127.0.0.1:7890").unwrap();
        let empty = AgentLaunch {
            command: String::new(),
            args: vec![],
            env: BTreeMap::new(),
            proxy: String::new(),
        };
        // Global toggle off by default (backward compatible)
        assert_eq!(resolve_proxy_url(&db, &empty), None);
        // Per-agent proxy always works even when global toggle is off
        let mut per = empty.clone();
        per.proxy = "http://127.0.0.1:10809".into();
        assert_eq!(resolve_proxy_url(&db, &per).as_deref(), Some("http://127.0.0.1:10809"));
        // Global toggle on -> inherited
        db.set_setting("network.acp_proxy_enabled", "1").unwrap();
        assert_eq!(resolve_proxy_url(&db, &empty).as_deref(), Some("http://127.0.0.1:7890"));
        // Explicit "direct" overrides global proxy
        let mut direct = empty.clone();
        direct.proxy = "direct".into();
        assert_eq!(resolve_proxy_url(&db, &direct), None);
    }

    #[test]
    fn detects_subagent_and_background_signals() {
        assert!(is_subagent_tool(&json!({ "kind": "subagent", "title": "Research" })));
        assert!(is_subagent_tool(&json!({ "kind": "execute", "rawInput": { "run_in_background": true } })));
        assert!(is_subagent_tool(&json!({ "title": "invoke_subagent: Codebase Researcher" })));
        assert!(is_subagent_tool(&json!({ "_meta": { "background": true } })));
        assert!(!is_subagent_tool(&json!({ "kind": "read", "title": "Read file" })));

        assert!(prompt_indicates_background(&json!({ "stopReason": "background" })));
        assert!(prompt_indicates_background(&json!({ "stopReason": "end_turn", "_meta": { "activeSubagents": 2 } })));
        assert!(!prompt_indicates_background(&json!({ "stopReason": "end_turn" })));
    }
}
