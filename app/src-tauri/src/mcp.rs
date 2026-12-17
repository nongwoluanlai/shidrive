//! ShiDrive MCP server: streamable-HTTP JSON-RPC endpoint + skills document.
//!
//! GET  /skills[?sharedsession=<contextId>]  → markdown skill document for agents
//! POST /mcp                                 → MCP (JSON-RPC 2.0): tools/list, tools/call
//!
//! Shared context model is git-like: every agent update is a commit
//! (seq version + summary + files + full snapshot). Stale writes are rejected
//! with guidance so the agent can re-read and merge, like a conflict.

use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::db::Db;
use crate::models::{ScheduleConfig, ScEntry, ScSnapshot, Workflow, WorkflowStep};

const MAX_OVERVIEW: usize = 2000;
const MAX_CONSTRAINTS: usize = 2000;
const MAX_ENTRY: usize = 500;
const MAX_ENTRIES: usize = 60;
const MAX_SUMMARY: usize = 600;
const MAX_FILES: usize = 30;

pub struct McpState {
    pub db: Arc<Db>,
    /// engine for workflow tools (run/list live runs)
    pub engine: std::sync::OnceLock<Arc<crate::engine::Engine>>,
    /// serialize context_update flows (check → write-through → snapshot → commit)
    pub commit_lock: std::sync::Mutex<()>,
}

pub fn port_from_settings(db: &Db) -> i64 {
    db.get_setting("mcp.port")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(8345)
        .clamp(1024, 65535)
}

/// Spawn the MCP HTTP server. Returns after binding; errors are logged.
pub fn start(app: AppHandle, db: Arc<Db>, engine: Arc<crate::engine::Engine>) {
    let port = port_from_settings(&db) as u16;
    let state = SHARED
        .get_or_init(|| Arc::new(McpState { db, commit_lock: std::sync::Mutex::new(()), engine: std::sync::OnceLock::from(engine) }))
        .clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = serve(app, state, port).await {
            log::error!("MCP server failed on port {port}: {e}");
        }
    });
}

/// 本机 MCP 的共享状态：HTTP 服务与全局助手（API 模式的工具调用在进程内执行）共用同一把提交锁
static SHARED: std::sync::OnceLock<Arc<McpState>> = std::sync::OnceLock::new();

async fn serve(app: AppHandle, state: Arc<McpState>, port: u16) -> Result<(), String> {
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) => {
            // surface the failure so the UI doesn't show a healthy service
            let _ = app.emit("mcp://status", json!({ "port": port, "running": false, "error": e.to_string() }));
            return Err(format!("bind: {e}"));
        }
    };
    log::info!("MCP server listening on http://127.0.0.1:{port}/mcp");
    let _ = app.emit("mcp://status", json!({ "port": port, "running": true }));
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                log::error!("MCP accept: {e}");
                continue;
            }
        };
        let state = state.clone();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = handle_conn(stream, state, app, port).await;
        });
    }
}

async fn handle_conn(mut stream: tokio::net::TcpStream, state: Arc<McpState>, app: AppHandle, port: u16) -> Result<(), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    // read until end of headers
    let header_end = loop {
        let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 64 * 1024 {
            return Ok(());
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_string();
    let (method, path) = {
        let mut it = request_line.split_whitespace();
        (
            it.next().unwrap_or_default().to_string(),
            it.next().unwrap_or_default().to_string(),
        )
    };
    let mut content_length = 0usize;
    let mut origin = String::new();
    let mut host = String::new();
    let mut hdr_ctx = String::new();
    let mut hdr_agent = String::new();
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        } else if lower.starts_with("origin:") {
            origin = line[7..].trim().to_string();
        } else if lower.starts_with("host:") {
            host = line[5..].trim().to_string();
        } else if lower.starts_with("x-shidrive-context:") {
            hdr_ctx = line[19..].trim().to_string();
        } else if lower.starts_with("x-shidrive-agent:") {
            hdr_agent = line[17..].trim().to_string();
        }
    }
    // 安全：本服务无鉴权且可创建/运行工作流（= 执行命令）。浏览器里任意网页都能向
    // 127.0.0.1 发「简单请求」（text/plain POST 无需预检，body 照样被解析执行），
    // DNS 重绑定还能绕过同源读取响应。Agent/CLI 客户端不带 Origin，且 Host 为本机，
    // 因此拒绝「非本机 Origin」与「非本机 Host」即可挡住浏览器侧攻击而不影响正常接入。
    if !local_host_ok(&host) || (!origin.is_empty() && !local_origin_ok(&origin)) {
        let body = "forbidden: non-local Origin/Host";
        let resp = format!("HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let _ = stream.write_all(resp.as_bytes()).await;
        return Ok(());
    }
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 8 * 1024 * 1024 {
            break;
        }
    }
    let body = buf[header_end.min(buf.len())..].to_vec();

    let (path_only, query) = match path.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (path.clone(), String::new()),
    };

    // 会话绑定：使驾为每个 ACP 会话注入的地址形如 /mcp?ctx=<contextId>&agent=<type>，
    // 工具的 context_id / 项目参数缺省时自动落到该会话的上下文与项目。
    // 全局助手以 /mcp?assistant=1 接入：不绑定项目，开放全部工具 + 助手专用工具
    let assistant = query_param(&query, "assistant").is_some_and(|v| !v.is_empty() && v != "0");
    let binding = if assistant { None } else { parse_binding(&query, &hdr_ctx, &hdr_agent) };
    let bound = binding.as_ref();

    // 按「请求」判定（而非响应体）：通知 / 客户端回包只回 202 空体；initialize 才下发会话头。
    let mut is_initialize = false;
    let (status, content_type, payload) = match (method.as_str(), path_only.as_str()) {
        ("GET", "/skills") => (200, "text/markdown; charset=utf-8", skills_document(&query, port)),
        ("POST", "/mcp") => {
            let parsed: Result<Value, _> = serde_json::from_slice(&body);
            match parsed {
                Ok(msg) => match classify_mcp_message(&msg) {
                    McpMessageKind::NoReply => {
                        // 通知 / 客户端回包不产生副作用（当前的通知均为 initialized、cancelled 等），
                        // 不调用 handle_mcp，免得无 id 的 tools/call 被当作通知静默执行。
                        // Streamable HTTP 规范要求回 202 Accepted + 空体，返回 JSON 会让 rmcp 判定通道关闭。
                        (202, "application/json", String::new())
                    }
                    McpMessageKind::Initialize => {
                        is_initialize = true;
                        (200, "application/json", handle_mcp(&state, &app, msg, bound, assistant).to_string())
                    }
                    McpMessageKind::Request => (200, "application/json", handle_mcp(&state, &app, msg, bound, assistant).to_string()),
                },
                Err(e) => (
                    200,
                    "application/json",
                    json!({"jsonrpc":"2.0","id":Value::Null,"error":{"code":-32700,"message":format!("请求不是合法的 JSON：{e}。MCP 端点要求 POST JSON-RPC 2.0，例如 {{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}}。")}}).to_string(),
                ),
            }
        }
        ("GET", "/health") => (200, "application/json", json!({"ok":true}).to_string()),
        _ => (404, "text/plain; charset=utf-8", "not found".to_string()),
    };

    // initialize 响应附带 Mcp-Session-Id（Streamable HTTP MCP 规范），
    // 部分客户端（rmcp）依赖它维持会话
    let session_header = if is_initialize && status == 200 {
        format!("Mcp-Session-Id: {}\r\n", uuid::Uuid::new_v4())
    } else {
        String::new()
    };
    let status_text = match status {
        200 => "OK",
        202 => "Accepted",
        _ => "Not Found",
    };
    let resp = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{session_header}Connection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(resp.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.write_all(payload.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Debug, PartialEq)]
enum McpMessageKind {
    /// 有 id 的 initialize 请求：响应附带 Mcp-Session-Id
    Initialize,
    /// 其他有 id 的请求：正常返回 JSON-RPC 响应
    Request,
    /// 通知（有 method 无 id）或客户端回包（无 method）：202 空体
    NoReply,
}

fn classify_mcp_message(msg: &Value) -> McpMessageKind {
    let has_id = msg.get("id").is_some_and(|id| !id.is_null());
    match msg.get("method").and_then(Value::as_str) {
        Some(_) if !has_id => McpMessageKind::NoReply,
        Some("initialize") => McpMessageKind::Initialize,
        Some(_) => McpMessageKind::Request,
        // 无 method：客户端对服务器请求的 result/error 回包
        None if msg.get("result").is_some() || msg.get("error").is_some() => McpMessageKind::NoReply,
        None => McpMessageKind::Request,
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    fn notifications_get_202_and_only_initialize_gets_session() {
        assert_eq!(classify_mcp_message(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})), McpMessageKind::NoReply);
        assert_eq!(classify_mcp_message(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{}})), McpMessageKind::NoReply);
        assert_eq!(classify_mcp_message(&json!({"jsonrpc":"2.0","id":1,"result":{}})), McpMessageKind::NoReply);
        assert_eq!(classify_mcp_message(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}})), McpMessageKind::Initialize);
        assert_eq!(classify_mcp_message(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})), McpMessageKind::Request);
        // 畸形消息（无 method 无 result）仍走正常路径，由 handle_mcp 返回错误
        assert_eq!(classify_mcp_message(&json!({"jsonrpc":"2.0","id":3})), McpMessageKind::Request);
    }
}

/// Host 头必须是本机（防 DNS 重绑定）。缺失 Host 的 HTTP/1.0 简易客户端放行。
pub(crate) fn local_host_ok(host: &str) -> bool {
    if host.is_empty() { return true; }
    let h = host.to_ascii_lowercase();
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.rsplit_once(':').map(|(n, p)| if p.chars().all(|c| c.is_ascii_digit()) { n } else { h.as_str() }).unwrap_or(&h)
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

/// 浏览器来源只允许本机页面（含使驾自身 WebView）；"null"（沙箱 iframe / file://）拒绝。
pub(crate) fn local_origin_ok(origin: &str) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    if o == "tauri://localhost" { return true; }
    let rest = match o.strip_prefix("http://").or_else(|| o.strip_prefix("https://")) {
        Some(r) => r,
        None => return false,
    };
    let host = rest.split('/').next().unwrap_or("");
    host == "tauri.localhost" || local_host_ok(host)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

// ---------- skills document ----------

fn skills_document(query: &str, port: u16) -> String {
    let shared = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("sharedsession="))
        .map(|s| s.to_string());
    let base = format!("http://127.0.0.1:{port}/mcp");
    let context_line = match &shared {
        Some(id) if !id.is_empty() && id != "1" => format!(
            "- **你的共享上下文 ID：`{id}`**。后续所有工具调用的 `context_id` 参数都使用它。"
        ),
        _ => "- 你还没有绑定共享上下文：请向用户询问 contextId（用户可在使驾界面点击「复制接入提示词」获得），再继续。".to_string(),
    };
    format!(
        r#"# 使驾 · 共享上下文技能（ShiDrive Shared Context Skill）

你好，编程 Agent。本技能让你接入使驾的**共享上下文**：多个 Agent（Codex / ZCode / …）围绕同一个项目上下文协作时，通过它共享 概述 / 待办 / 进展 / 注意 / 约束，并像 git 一样留下提交记录。用户可以在界面上查看每一次提交（版本 + 摘要 + 涉及文件 + 快照），所以**提交质量 = 你的工作交接质量**。

## 连接信息

- MCP 端点（POST，JSON-RPC 2.0）：`{base}`
- 若你的运行环境已由使驾注入名为 `shidrive` 的 MCP 服务，直接调用工具即可，无需手工发 HTTP。
{context_line}

## 可用工具

| 工具 | 用途 |
|---|---|
| `context_get` | 读取完整共享上下文（概述/待办/进展/注意/约束 + 当前版本号） |
| `context_get_version` | 只查当前版本号与最近提交摘要（开工前检查是否落后） |
| `context_update` | 提交更新：`base_version` + 本次摘要 + 涉及文件 + 变更的章节 |
| `context_history` | 浏览提交历史（谁在什么时候做了什么、改了哪些文件） |
| `context_search` | 按关键词搜索历史提交的摘要 / 涉及文件 / 内容 |
| `workflow_list` | 列出项目的工作流（由使驾会话注入时默认当前会话的项目，否则默认「无项目」；可用 project_name 或 context_id 定位项目） |
| `workflow_get` / `workflow_create` / `workflow_update` / `workflow_delete` | 查看/创建/更新/删除项目工作流。支持 `ui_html` 字段为工作流提供自定义交互表单/小工具面板（支持表单联动与动态调用工作流） |
| `workflow_run` | 立即运行某个工作流（支持可选 `env` 覆盖本次变量），返回 run_id |
| `workflow_run_status` | 按 run_id 查询运行状态与日志末尾（运行后用它确认结果） |
| `ui_theme_get` | 读取使驾当前的主题/皮肤/实时 CSS 变量与自定义工作流面板开发规范（编写 `ui_html` 前先调用它以贴合用户当前主题） |

## 工作规范

1. **开工前**：先 `context_get_version` 检查版本；如果你记忆中的版本落后，先 `context_get` 阅读最新内容再动手。
2. **提交**：完成一轮工作后调用 `context_update`：
   - `base_version` = 你读到的版本号（不一致会被拒绝，像 git 冲突一样，请重新读取后合并再提交）；
   - `summary` = 本次提交摘要（做了什么、为什么）；
   - `files` = 本次改动的核心文件，**用相对于项目根目录的路径**（大量修改时只记关键文件）；
   - `updates` 里只放你实际改动的章节：`overview` / `todos`(含 status: open/done) / `progress` / `notes` / `constraints`。
3. **精简记录**：概述 ≤ {MAX_OVERVIEW} 字、约束 ≤ {MAX_CONSTRAINTS} 字、每条记录 ≤ {MAX_ENTRY} 字、每类 ≤ {MAX_ENTRIES} 条、摘要 ≤ {MAX_SUMMARY} 字。超限会被拒绝并提示你精简；更旧的细节依赖 `context_history` / `context_search`，不要把上下文写成流水账。

## 交接质量要求（提交前自检，最重要）

> 自检问题：**一个新的 Agent 只读这份共享上下文（不看聊天记录），能否不问用户就直接接手工作？** 不能就补齐再提交。

- `overview` 必须包含：
  - 项目一句话定位 + 当前阶段；
  - **关键文档路径**：README / 需求或计划文档 / 设计文档 / 关键配置的位置（绝对路径或项目相对路径）；
  - 构建、运行、测试命令；技术栈要点；重要端口与数据位置。
  - 若发现 overview 缺少以上任何一项，**主动补全**，不要原样维持。
- `progress` 每条 = 做了什么 + 为什么 + 结果（成功/失败/遗留）。保留最近 3~5 轮工作的完整轨迹；被精简掉的旧轨迹靠提交历史追溯。
- 用户的新诉求、纠正、偏好 → 记入 `notes` 或 `constraints`，避免下一个 Agent 重蹈覆辙。
- 完成用户明确交办的事项后，把对应 `todos` 标记 done 并移入 `progress`。

## 章节语义

- `overview`：项目定位 + 文档/构建入口 + 当前阶段归纳（精炼但足以交接）
- `todos`：未完成事项
- `progress`：已完成事项、成功/失败尝试（可交接的工作轨迹）
- `notes`：不明确、待确认、需要注意的事项
- `constraints`：用户明确要求的项目约束
"#,
        MAX_OVERVIEW = MAX_OVERVIEW,
        MAX_CONSTRAINTS = MAX_CONSTRAINTS,
        MAX_ENTRY = MAX_ENTRY,
        MAX_ENTRIES = MAX_ENTRIES,
        MAX_SUMMARY = MAX_SUMMARY,
    )
}

// ---------- MCP protocol ----------

fn handle_mcp(state: &McpState, app: &AppHandle, msg: Value, bound: Option<&Binding>, assistant: bool) -> Value {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or_default().to_string();
    let params = msg.get("params").cloned().unwrap_or(json!({}));
    let info = bound.and_then(|b| bound_info(&state.db, &b.context_id));

    match method.as_str() {
        "initialize" => {
            let mut result = json!({
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "shidrive", "title": "使驾共享上下文", "version": env!("CARGO_PKG_VERSION") }
            });
            if assistant {
                result["instructions"] = Value::String(assistant_instructions().into());
            } else if let (Some(b), Some(info)) = (bound, info.as_ref()) {
                result["instructions"] = Value::String(server_instructions(info, &b.agent));
            }
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        "notifications/initialized" | "notification/initialized" => {
            json!({"jsonrpc":"2.0","id":id,"result":{}})
        }
        "ping" => json!({"jsonrpc":"2.0","id":id,"result":{}}),
        "tools/list" => {
            let tools = match info.as_ref() {
                _ if assistant => assistant_tool_definitions(),
                Some(info) => bind_tool_definitions(tool_definitions(), info),
                None => tool_definitions(),
            };
            json!({"jsonrpc":"2.0","id":id,"result":{"tools": tools}})
        }
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
            let mut args = params.get("arguments").cloned().unwrap_or(json!({}));
            if let (Some(b), Some(_)) = (bound, info.as_ref()) {
                args = apply_binding(b, &name, args);
            }
            let r = if assistant { call_assistant_tool(state, app, &name, &args) } else { call_tool(state, app, &name, &args) };
            match r {
                Ok(text) => json!({
                    "jsonrpc":"2.0","id":id,
                    "result":{"content":[{"type":"text","text":text}],"isError":false}
                }),
                Err(e) => json!({
                    "jsonrpc":"2.0","id":id,
                    "result":{"content":[{"type":"text","text":e}],"isError":true}
                }),
            }
        }
        other => json!({
            "jsonrpc":"2.0","id":id,
            "error":{"code":-32601,"message":format!("未知方法 {other}。可用方法：initialize、tools/list、tools/call（工具见 tools/list）。")}
        }),
    }
}

// ---------- 全局助手接入 ----------

fn assistant_instructions() -> &'static str {
    "你是使驾（ShiDrive）的全局助手，这里是使驾本机服务，开放了全部工具：shidrive_overview 查看项目与共享上下文；\
context_* 读写共享上下文（需 context_id）；workflow_* 管理 / 运行工作流（project_name 省略 = 「无项目」）；\
assistant_schedule_* 给自己设、查、取消定时（到点使驾会唤醒你）。会改动或执行东西的操作只在用户明确要求时做。"
}

/// 助手可见的工具：标准工具 + 总览 + 助手专用工具
pub fn assistant_tool_definitions() -> Value {
    let mut tools = tool_definitions();
    if let Some(arr) = tools.as_array_mut() {
        arr.push(json!({
            "name": "shidrive_overview",
            "description": "使驾总览：所有项目（名称 / 根目录 / 工作流数）及其共享上下文（context_id / 名称）。调用 context_* 前用它拿 context_id，调用 workflow_* 时用其中的项目名作 project_name。",
            "inputSchema": { "type": "object", "properties": {} }
        }));
        if let Value::Array(more) = crate::assistant::mcp_tool_definitions() { arr.extend(more); }
    }
    tools
}

/// 同上，转成 OpenAI function calling 的格式（API 模式）
pub fn assistant_function_tools() -> Value {
    Value::Array(
        assistant_tool_definitions()
            .as_array()
            .map(|a| a.iter().map(|t| json!({ "type": "function", "function": {
                "name": t["name"], "description": t["description"], "parameters": t["inputSchema"]
            }})).collect())
            .unwrap_or_default(),
    )
}

fn overview(state: &McpState) -> Result<Value, String> {
    let mut out = Vec::new();
    for p in state.db.list_projects()? {
        let contexts: Vec<Value> = state.db.list_contexts(&p.id)?.iter().map(|c| json!({ "context_id": c.id, "name": c.name })).collect();
        let workflows = state.db.list_workflows(&p.id).map(|l| l.len()).unwrap_or(0);
        out.push(json!({ "project_name": p.name, "root": p.root_path, "workflows": workflows, "contexts": contexts }));
    }
    Ok(json_bytes(&json!({ "projects": out, "hint": "「无项目」下的工作流省略 project_name 即可；你自己设的定时也在那里（用 assistant_schedule_list 查看）。" })))
}

fn call_assistant_tool(state: &McpState, app: &AppHandle, name: &str, args: &Value) -> Result<Value, String> {
    if name == "shidrive_overview" { return overview(state); }
    if let Some(r) = crate::assistant::mcp_call(&state.db, name, args) {
        let v = r?;
        if name != "assistant_schedule_list" {
            let _ = app.emit(crate::assistant::EVT_SCHEDULES, json!({ "tool": name, "result": v }));
        }
        return Ok(json_bytes(&v));
    }
    call_tool(state, app, name, args).map_err(|e| {
        if e.starts_with("未知工具") { format!("{e} 另有：shidrive_overview、assistant_schedule_create、assistant_schedule_list、assistant_schedule_cancel。") } else { e }
    })
}

/// 全局助手（API 模式）在进程内调用 MCP 工具，返回给模型的文本
pub fn assistant_call(app: &AppHandle, name: &str, args: &Value) -> Result<String, String> {
    let state = SHARED.get().ok_or("使驾本机 MCP 未启动")?;
    call_assistant_tool(state, app, name, args).map(|v| match v {
        Value::String(s) => s,
        other => other.to_string(),
    })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "context_get",
            "description": "读取共享上下文完整内容（概述/待办/进展/注意/约束 + 当前版本号 version）",
            "inputSchema": { "type":"object", "required":["context_id"], "properties":{
                "context_id": {"type":"string","description":"共享上下文 ID（由接入提示词或用户给出）"}
            }}
        },
        {
            "name": "context_get_version",
            "description": "轻量查询当前版本号与最近一次提交摘要，用于开工前判断本地认知是否落后",
            "inputSchema": { "type":"object", "required":["context_id"], "properties":{
                "context_id": {"type":"string"}
            }}
        },
        {
            "name": "context_update",
            "description": "提交一轮共享上下文更新（git 式）。base_version 不匹配当前版本会被拒绝并提示重新读取合并。JSON 字符串里的 Windows 路径反斜杠须写成 \\\\（或改用 /），否则 \\t、\\n 等会被解析成控制字符（服务端会尽量还原路径中的误转义）。",
            "inputSchema": { "type":"object", "required":["context_id","base_version","summary"], "properties":{
                "context_id": {"type":"string"},
                "base_version": {"type":"integer","description":"你读取内容时的版本号"},
                "summary": {"type":"string","description":"本次提交摘要：做了哪些工作"},
                "files": {"type":"array","items":{"type":"string"},"description":"本次改动的核心文件路径"},
                "updates": { "type":"object", "description":"要替换的章节（只传改动过的）", "properties":{
                    "overview": {"type":"string"},
                    "todos": {"type":"array","items":{"type":"object","properties":{"content":{"type":"string"},"status":{"type":"string","enum":["open","done"]}},"required":["content"]}},
                    "progress": {"type":"array","items":{"type":"object","properties":{"content":{"type":"string"}},"required":["content"]}},
                    "notes": {"type":"array","items":{"type":"object","properties":{"content":{"type":"string"}},"required":["content"]}},
                    "constraints": {"type":"string"}
                }}
            }}
        },
        {
            "name": "context_history",
            "description": "浏览提交历史（最新在前），可按 limit 控制条数",
            "inputSchema": { "type":"object", "required":["context_id"], "properties":{
                "context_id": {"type":"string"},
                "limit": {"type":"integer","description":"默认 20"}
            }}
        },
        {
            "name": "context_search",
            "description": "按关键词搜索历史提交的摘要/涉及文件/内容，用于找回被精简掉的信息",
            "inputSchema": { "type":"object", "required":["context_id","query"], "properties":{
                "context_id": {"type":"string"},
                "query": {"type":"string"},
                "limit": {"type":"integer"}
            }}
        },
        {
            "name": "workflow_list",
            "description": "列出项目的工作流（默认「无项目」，可用 project_name 或 context_id 指定项目）",
            "inputSchema": { "type":"object", "properties":{
                "project_name": {"type":"string","description":"项目名称（默认：无项目）"},
                "context_id": {"type":"string","description":"共享上下文 ID，用于定位其所属项目"}
            }}
        },
        {
            "name": "workflow_get",
            "description": "读取工作流完整定义（步骤/连线/环境变量/调度）",
            "inputSchema": { "type":"object", "required":["name"], "properties":{
                "name": {"type":"string","description":"工作流名称或 id"},
                "project_name": {"type":"string"},
                "context_id": {"type":"string"}
            }}
        },
        {
            "name": "workflow_create",
            "description": "在项目中创建工作流。返回 graph（最终索引与连线的简明结构）和 auto_adjustments（自动做了什么），请据此核对。连线写错（越界/自环/成环/连到注释）会直接报错而不是静默丢弃。",
            "inputSchema": { "type":"object", "required":["name","steps"], "properties":{
                "name": {"type":"string","description":"工作流名称"},
                "steps": {"type":"array","description":"节点数组，数组下标即节点索引（连线用它）。可省略 start：会自动插入到最前（此时你的索引整体 +1，返回的 graph 字段会给出最终索引）。类型：\n- shell：{\"type\":\"shell\",\"name\":\"构建\",\"command\":\"pnpm build\",\"cwd\":\"\",\"shell\":\"cmd|powershell|python\",\"timeout_sec\":600,\"continue_on_error\":false}（cwd 留空=项目根目录）\n- agent：{\"type\":\"agent\",\"name\":\"审查\",\"context_id\":\"<上下文id>\",\"agent_type\":\"codex|zcode\",\"prompt\":\"...\",\"session_id\":null}（session_id 为空=临时会话）\n- env：{\"type\":\"env\",\"name\":\"\",\"vars\":{\"KEY\":\"value\"}}\n- delay：{\"type\":\"delay\",\"seconds\":5}\n- balloon（系统气泡通知）：{\"type\":\"balloon\",\"title\":\"完成\",\"message\":\"...\",\"click_action\":\"none|open|url\",\"click_target\":\"\",\"sound\":false}\n- assistant（交给使驾全局助手处理，相当于给助手发一条消息；助手带人设与长期记忆，回复显示在助手气泡里，需用户已启用全局助手）：{\"type\":\"assistant\",\"name\":\"\",\"message\":\"...\",\"timeout_sec\":600}，产出 {{env.<节点名>_reply}}\n- note（画布注释，不执行、不要连线）：{\"type\":\"note\",\"text\":\"...\"}\n模板：{{env.KEY}}、{{date:%Y%m%d}}；shell 节点结束后产出 {{env.<节点名>_stdout}} / _stderr / _exit（无名时为 step<序号>）。坐标 x/y 可省略——会按连线自动分层布局。","items": {"type":"object"}},
                "edges": {"type":"array","description":"有向连线（无环）。写法任选：{\"from\":0,\"to\":1}、{\"source\":\"构建\",\"target\":\"测试\"}、[0,1]；端点可用索引或唯一的节点名。索引基于你传入的 steps。省略或 [] = 按顺序串联。所有无前驱节点会自动从开始节点并行起跑。并行示例（打包后同时上传和通知）：steps=[打包,上传,通知] edges=[[0,1],[0,2]]。"},
                "auto_layout": {"type":"boolean","description":"强制按连线重新布局（默认仅在有节点未给坐标时布局）"},
                "env": {"type":"object","description":"工作流级环境变量（值支持 {{date:格式}} 插值）"},
                "ui_html": {"type":"string","description":"可选：工作流自定义交互面板 HTML/CSS/JS（在隔离沙箱 iframe 内运行，直接复用使驾当前主题 CSS 变量，通过 window.shidrive 与工作流变量/运行/日志联动；开发前请先调用 ui_theme_get 查看当前主题与接口规范）"},
                "schedule": {"type":"object","description":"定时调度 {\"kind\":\"interval|daily|weekly|once\", ...}；once 可加 \"delete_after_run\":true（成功执行后删除自身）；省略为手动"},
                "description": {"type":"string"},
                "enabled": {"type":"boolean","description":"默认 true"},
                "project_name": {"type":"string"},
                "context_id": {"type":"string"}
            }}
        },
        {
            "name": "workflow_update",
            "description": "更新工作流（可改名称/描述/步骤/连线/环境变量/调度/启用）。未提供的字段保持不变。传 steps 即整体替换节点（规则同 workflow_create）；只传 edges 时索引基于当前节点（先用 workflow_get 查看 graph）；只想整理画布可仅传 auto_layout=true。",
            "inputSchema": { "type":"object", "required":["name"], "properties":{
                "name": {"type":"string","description":"要更新的工作流名称或 id"},
                "new_name": {"type":"string"},
                "description": {"type":"string"},
                "steps": {"type":"array","description":"整体替换节点，格式同 workflow_create.steps","items":{"type":"object"}},
                "edges": {"type":"array","description":"格式同 workflow_create.edges"},
                "auto_layout": {"type":"boolean","description":"按连线重新自动布局"},
                "env": {"type":"object"},
                "ui_html": {"type":"string","description":"更新工作流自定义交互面板 HTML/CSS/JS（传空字符串可清空自定义面板）"},
                "schedule": {"type":"object"},
                "enabled": {"type":"boolean"},
                "project_name": {"type":"string"},
                "context_id": {"type":"string"}
            }}
        },
        {
            "name": "workflow_delete",
            "description": "删除工作流（运行历史一并删除）",
            "inputSchema": { "type":"object", "required":["name"], "properties":{
                "name": {"type":"string"},
                "project_name": {"type":"string"},
                "context_id": {"type":"string"}
            }}
        },
        {
            "name": "workflow_run",
            "description": "立即运行工作流（异步启动），返回 run_id；随后用 workflow_run_status 轮询结果与日志",
            "inputSchema": { "type":"object", "required":["name"], "properties":{
                "name": {"type":"string"},
                "env": {"type":"object","description":"可选：本次运行的变量覆盖（键值对）"},
                "project_name": {"type":"string"},
                "context_id": {"type":"string"}
            }}
        },
        {
            "name": "workflow_run_status",
            "description": "查询一次工作流运行的状态（running/success/failed/stopped）与日志末尾",
            "inputSchema": { "type":"object", "required":["run_id"], "properties":{
                "run_id": {"type":"string","description":"workflow_run 返回的 run_id"},
                "tail_lines": {"type":"integer","description":"返回日志末尾行数，默认 80"}
            }}
        },
        {
            "name": "ui_theme_get",
            "description": "读取使驾当前界面主题配置（明暗预设、强调色、圆角、字号、当前皮肤与实时计算后的 CSS 变量），以及工作流自定义面板 ui_html 的样式变量与 window.shidrive 联动 API 规范。开发工作流自定义页面前应先调用此工具。",
            "inputSchema": { "type":"object", "properties":{} }
        }
    ])
}

fn tool_error(msg: String) -> Result<Value, String> {
    Err(msg)
}

const KNOWN_TOOLS: [&str; 13] = [
    "context_get",
    "context_get_version",
    "context_update",
    "context_history",
    "context_search",
    "workflow_list",
    "workflow_get",
    "workflow_create",
    "workflow_update",
    "workflow_delete",
    "workflow_run",
    "workflow_run_status",
    "ui_theme_get",
];

pub(crate) fn call_tool(state: &McpState, _app: &AppHandle, name: &str, args: &Value) -> Result<Value, String> {
    // 工具名校验优先于 context 校验，报错指引才准确
    if !KNOWN_TOOLS.contains(&name) {
        return tool_error(format!(
            "未知工具 {name}。可用工具：{}。",
            KNOWN_TOOLS.join("、")
        ));
    }
    if name == "ui_theme_get" {
        return call_ui_theme_get(state);
    }
    // 工作流工具不依赖共享上下文，走独立分发
    if name.starts_with("workflow_") {
        return call_workflow_tool(Some(_app), state, name, args);
    }
    let ctx_id = args.get("context_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    if ctx_id.is_empty() {
        return tool_error("缺少必填参数 context_id。它来自你的接入提示词（/skills?sharedsession=<id>），或直接向用户询问。".into());
    }
    let ctx = match state.db.get_context_row(&ctx_id) {
        Some(c) => c,
        None => {
            return tool_error(format!(
                "共享上下文 {ctx_id} 不存在。请确认 context_id 是否正确（使驾界面的「复制接入提示词」按钮可重新获取）。"
            ))
        }
    };

    match name {
        "context_get" => {
            let (head, snap) = snapshot_live(state, &ctx_id)?;
            Ok(json_bytes(&json!({
                "version": head,
                "context": { "id": ctx.id, "name": ctx.name },
                "sections": snap,
                "hint": "提交更新时请携带该 version 作为 base_version；只传你实际改动的章节。"
            })))
        }
        "context_get_version" => {
            let head = state.db.sc_head_seq(&ctx_id)?;
            let last = state.db.sc_list_commits(&ctx_id, 1)?.into_iter().next();
            Ok(json_bytes(&json!({
                "version": head,
                "last_commit": last.map(|c| json!({
                    "seq": c.seq, "summary": c.summary, "agent": c.agent_type, "time": c.created_at
                })).unwrap_or(Value::Null)
            })))
        }
        "context_update" => {
            let base = args.get("base_version").and_then(|v| v.as_i64()).ok_or_else(|| {
                "缺少必填参数 base_version（整数，来自 context_get 返回的 version）。".to_string()
            })?;
            let summary = args.get("summary").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            if summary.trim().is_empty() {
                return tool_error("缺少必填参数 summary（本次提交摘要）。请简述这轮做了哪些工作。".into());
            }
            // Serialize update flows so the conflict message below can quote the exact
            // commits that won; the authoritative CAS check happens inside the DB
            // transaction (sc_commit_patch) together with every write.
            let _guard = state.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
            let head = state.db.sc_head_seq(&ctx_id)?;
            if base != head {
                let last = state.db.sc_list_commits(&ctx_id, 3)?;
                return tool_error(format!(
                    "版本冲突：你提交的 base_version={base}，但当前已是 {head}（其他 Agent 或用户在你读取后更新了上下文，类似 git 冲突）。请先调用 context_get 获取最新内容，合并你的改动后用新的 version 重新提交。最近提交：{}",
                    serde_json::to_string(&last.iter().map(|c| json!({"seq":c.seq,"summary":c.summary})).collect::<Vec<_>>()).unwrap_or_default()
                ));
            }

            // FIX-01：同一请求可能同时带 overview 与 constraints —— 合并为一次写入。
            let updates = args.get("updates").cloned().unwrap_or(json!({}));
            let conv = |list: &Value| -> Vec<ScEntry> {
                list.as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|e| {
                                let content = repair_escapes(e.get("content").and_then(|c| c.as_str())?);
                                Some(ScEntry {
                                    content: clamp_str(&content, MAX_ENTRY, "entry"),
                                    status: e.get("status").and_then(|s| s.as_str()).unwrap_or("open").to_string(),
                                })
                            })
                            .take(MAX_ENTRIES)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let patch = crate::db::ScPatch {
                overview: updates.get("overview").and_then(|v| v.as_str()).map(|v| clamp_str(&repair_escapes(v), MAX_OVERVIEW, "overview")),
                constraints: updates
                    .get("constraints")
                    .and_then(|v| v.as_str())
                    .map(|v| clamp_str(&repair_escapes(v), MAX_CONSTRAINTS, "constraints")),
                todos: updates.get("todos").map(&conv),
                progress: updates.get("progress").map(&conv),
                notes: updates.get("notes").map(&conv),
            };
            let files: Vec<String> = args
                .get("files")
                .and_then(|f| f.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(repair_path)).take(MAX_FILES).collect())
                .unwrap_or_default();
            let summary = repair_escapes(&summary);
            let meta = crate::db::ScCommitMeta {
                agent_type: args.get("agent_type").and_then(|v| v.as_str()).unwrap_or("unknown").to_string(),
                session_id: args.get("session_id").and_then(|v| v.as_str()).map(|s| s.to_string()),
                summary: clamp_str(&summary, MAX_SUMMARY, "summary"),
                files: files.clone(),
            };
            // One transaction: version check → overview/constraints → entry lists →
            // snapshot → commit row. Any failure rolls everything back.
            let commit = state.db.sc_commit_patch(&ctx_id, head, &patch, &meta).map_err(|e| {
                if let Some(actual) = e.strip_prefix("__conflict__:") {
                    format!(
                        "版本冲突：提交时检测到当前版本已是 {actual}（其他 Agent 在你读取后先提交了）。请先调用 context_get 获取最新内容，合并你的改动后用新的 version 重新提交。"
                    )
                } else {
                    e
                }
            })?;
            let _ = _app.emit(
                "sc://commit",
                json!({"contextId": ctx_id, "seq": commit.seq, "summary": commit.summary, "agent": commit.agent_type}),
            );
            Ok(json_bytes(&json!({
                "version": commit.seq,
                "message": format!("提交成功：v{} 已写入共享上下文，界面已同步。", commit.seq),
                "summary": commit.summary,
                "files": files
            })))
        }
        "context_history" => {
            let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(20).clamp(1, 100);
            let commits = state.db.sc_list_commits(&ctx_id, limit)?;
            let list: Vec<Value> = commits
                .iter()
                .map(|c| json!({"seq": c.seq, "time": c.created_at, "agent": c.agent_type, "summary": c.summary, "files": serde_json::from_str::<Value>(&c.files).unwrap_or(json!([]))}))
                .collect();
            Ok(json_bytes(&json!({"head": state.db.sc_head_seq(&ctx_id)?, "commits": list})))
        }
        "context_search" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            if q.trim().is_empty() {
                return tool_error("缺少必填参数 query（搜索关键词）。".into());
            }
            let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(10).clamp(1, 50);
            let hits = state.db.sc_search(&ctx_id, &q, limit)?;
            if hits.is_empty() {
                return Ok(json_bytes(&json!({"matches": [], "hint": "没有匹配的提交；试试更短的关键词，或到 context_history 浏览。"})));
            }
            let list: Vec<Value> = hits
                .iter()
                .map(|c| json!({"seq": c.seq, "time": c.created_at, "agent": c.agent_type, "summary": c.summary, "files": serde_json::from_str::<Value>(&c.files).unwrap_or(json!([]))}))
                .collect();
            Ok(json_bytes(&json!({"matches": list})))
        }
        other => tool_error(format!("未知工具 {other}。")),
    }
}

fn json_bytes(v: &Value) -> Value {
    // tools return text content; pass pretty JSON string
    Value::String(serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))
}

// ---------- 反斜杠转义修复 ----------
//
// Agent 手写 JSON 时常把 Windows 路径里的 `\` 原样写出（应写 `\\`）。`\t` `\n` `\r` `\b` `\f`
// 恰好是合法的 JSON 转义，于是 `D:\tools` 到达这里时已经变成了「D: + 制表符 + ools」。
// 服务端无法拿到原始字节，只能按上下文启发式还原：
// - 退格(0x08) / 换页(0x0C)：正常文本里不会出现，一律还原为 `\b` / `\f`；
// - 制表符 / 孤立回车：两侧都是路径字符（字母数字 _ . - : \ / 等）时还原；
// - 换行：两侧是路径字符、前面的词形似路径（含 `\` `/` 或以盘符开头），且后一个字符为
//   小写字母/数字/下划线时才还原（避免把「路径结尾 + 正常换行」误伤）。
// `files` 字段只放路径，其中的控制字符一律还原。

fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | ':' | '\\' | '/' | '~' | '$' | '%' | '@' | '+' | '#')
}

/// 前一个「词」（到空白/引号/括号为止）是否形似路径。
fn prev_token_is_pathlike(chars: &[char], i: usize) -> bool {
    let mut start = i;
    while start > 0 {
        let c = chars[start - 1];
        if c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | '（' | '「' | '[' | '<' | '，' | '：' | ',' | '=') {
            break;
        }
        start -= 1;
    }
    let tok = &chars[start..i];
    if tok.is_empty() {
        return false;
    }
    let drive = tok.len() >= 2 && tok[0].is_ascii_alphabetic() && tok[1] == ':';
    drive || tok.iter().any(|c| matches!(c, '\\' | '/'))
}

pub(crate) fn repair_escapes(s: &str) -> String {
    if !s.chars().any(|c| matches!(c, '\t' | '\n' | '\r' | '\u{8}' | '\u{c}')) {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();
        let between_path = prev.is_some_and(is_path_char) && next.is_some_and(is_path_char);
        match c {
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\t' if between_path => out.push_str("\\t"),
            '\r' if between_path && next != Some('\n') => out.push_str("\\r"),
            '\n' if between_path
                && next.is_some_and(|n| n.is_ascii_lowercase() || n.is_ascii_digit() || n == '_')
                && prev_token_is_pathlike(&chars, i) =>
            {
                out.push_str("\\n")
            }
            _ => out.push(c),
        }
    }
    out
}

/// `files` 只放路径：其中的控制字符一律还原成被误解析前的转义序列。
pub(crate) fn repair_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().chars() {
        match c {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn clamp_str(s: &str, max: usize, field: &str) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str(&format!("…（超过 {field} 上限 {max} 字，已被截断；请保持精简，细节写入提交摘要或用 context_search 查历史）"));
    out
}

/// Snapshot the CURRENT live context tables (working tree).
fn snapshot_live(state: &McpState, context_id: &str) -> Result<(i64, ScSnapshot), String> {
    state.db.sc_snapshot(context_id)
}

// ---------- workflow MCP tools ----------

/// Resolve the target project: explicit project_name → context_id's project → 无项目.
fn resolve_project_id(state: &McpState, args: &Value) -> Result<String, String> {
    if let Some(name) = args.get("project_name").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
        let projects = state.db.list_projects()?;
        return projects
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.id.clone())
            .ok_or_else(|| format!("项目「{name}」不存在。可先在使驾界面创建，或用 workflow_list 查看现有项目的工作流。"));
    }
    if let Some(cid) = args.get("context_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        if let Some(c) = state.db.get_context_row(cid) {
            return Ok(c.project_id);
        }
        return Err(format!("共享上下文 {cid} 不存在。可改用 project_name 参数直接指定项目。"));
    }
    Ok(crate::models::NO_PROJECT_ID.to_string())
}

fn find_workflow_by_name_or_id(state: &McpState, project_id: &str, key: &str) -> Result<Option<Workflow>, String> {
    let list = state.db.list_workflows(project_id)?;
    Ok(list.into_iter().find(|w| w.id == key || w.name == key))
}

fn wf_public(w: &Workflow) -> Value {
    json!({
        "id": w.id,
        "name": w.name,
        "description": w.description,
        "enabled": w.enabled,
        "trigger_type": w.trigger_type,
        "schedule": w.schedule,
        "steps": w.steps,
        "edges": w.edges,
        "env": w.env,
        "ui_html": w.ui_html,
        "next_run_at": w.next_run_at,
        "last_run_at": w.last_run_at,
    })
}

/// 创建/更新工作流的精简回执：超长 ui_html（>2KB）只回传摘要与字节数，避免把十余 KB HTML 重复塞回 Agent 上下文。
fn wf_public_compact(w: &Workflow) -> Value {
    let ui_field = if w.ui_html.len() > 2048 {
        Value::String(format!("（已保存自定义 UI 面板，共 {} 字节；如需全文请调 workflow_get）", w.ui_html.len()))
    } else {
        Value::String(w.ui_html.clone())
    };
    json!({
        "id": w.id,
        "name": w.name,
        "description": w.description,
        "enabled": w.enabled,
        "trigger_type": w.trigger_type,
        "schedule": w.schedule,
        "steps": w.steps,
        "edges": w.edges,
        "env": w.env,
        "ui_html": ui_field,
        "ui_html_bytes": w.ui_html.len(),
        "next_run_at": w.next_run_at,
        "last_run_at": w.last_run_at,
    })
}

fn call_ui_theme_get(state: &McpState) -> Result<Value, String> {
    let theme: Value = state
        .db
        .get_setting("ui.theme")?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({ "preset": "dark", "accent": "#4da3ff", "radius": 10, "font_size": 14 }));
    let skin = state
        .db
        .get_setting("ui.skin")?
        .unwrap_or_else(|| "default".into());
    let css_vars: Value = state
        .db
        .get_setting("ui.theme_vars")?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| {
            json!({
                "preset": theme.get("preset").and_then(|v| v.as_str()).unwrap_or("dark"),
                "--bg": "#0e1017",
                "--bg-panel": "#141722",
                "--bg-elev": "#1b1f2e",
                "--bg-elev2": "#232840",
                "--border": "#262c40",
                "--border-soft": "#1f2436",
                "--text": "#e7eaf3",
                "--text-dim": "#9ba3b8",
                "--text-faint": "#69708a",
                "--accent": theme.get("accent").and_then(|v| v.as_str()).unwrap_or("#4da3ff"),
                "--accent-contrast": "#0a1020",
                "--ok": "#4cc38a",
                "--warn": "#e8a33d",
                "--danger": "#e5686f",
                "--code-bg": "#10131d",
                "--radius": "10px"
            })
        });
    Ok(json_bytes(&json!({
        "theme": theme,
        "skin": skin,
        "css_vars": css_vars,
        "workflow_ui_guide": {
            "overview": "为工作流设置 ui_html（纯 HTML 片段，可含 <style> 与 <script>）即可在工作流页「工具面板」渲染交互式表单/小工具，无需构建打包。",
            "theming": "宿主 iframe 自动注入使驾当前主题/皮肤的实时 CSS 变量（--bg, --bg-panel, --bg-elev, --bg-elev2, --border, --border-soft, --text, --text-dim, --text-faint, --accent, --accent-contrast, --ok, --warn, --danger, --code-bg, --radius, --font, --mono, --font-size），请优先使用 var(--...) 而不是硬编码颜色，并避免依赖外网 CDN。",
            "built_in_classes": [
                ".card（面板卡片）", ".grid / .grid-2 / .row（布局）", ".field（表单项，含 label 与 input/select/textarea）",
                ".btn / .btn.primary / .btn.danger / .btn.sm（按钮）", ".badge / .badge.ok / .badge.warn / .badge.danger / .badge.accent（状态徽章）",
                ".hint / .dim / .mono（辅助文本与等宽字体）"
            ],
            "js_bridge": {
                "window.shidrive.getState()": "Promise<{ workflowId, workflowName, description, projectRoot, env, stepEnv, running, runId, status, lastRun, theme }>",
                "window.shidrive.getRuns(limit?)": "Promise<Array<{ id, status, trigger, started_at, finished_at, log }>> — 查询最近运行历史",
                "window.shidrive.setEnv(patch)": "Promise<void> — 写回工作流变量（同步更新 workflow.env 与同名变量节点，自动防抖保存）",
                "window.shidrive.run(envOverrides?)": "Promise<boolean> — 用指定变量覆盖立即运行工作流并展开日志",
                "window.shidrive.stop()": "Promise<void> — 停止当前运行",
                "window.shidrive.pickFolder(title?)": "Promise<string | null> — 唤起系统目录选择器",
                "window.shidrive.copy(text)": "Promise<void> — 复制文本到剪贴板",
                "window.shidrive.toast(kind, text)": "void — 触发使驾右下角提示（kind: info|ok|warn|error）",
                "window.shidrive.onLog(cb)": "订阅实时运行日志 (chunk, fullLog, runId, reset)",
                "window.shidrive.onStatus(cb)": "订阅运行状态变化 ({ running, runId, status })，status 含 running/success/failed/stopped/idle",
                "window.shidrive.onTheme(cb)": "订阅主题实时切换 ({ preset, vars })"
            }
        }
    })))
}

fn parse_steps(raw: &Value) -> Result<Vec<WorkflowStep>, String> {
    match raw {
        Value::Array(_) => serde_json::from_value::<Vec<WorkflowStep>>(raw.clone()).map_err(|e| {
            format!("steps 格式不正确：{e}。每个步骤形如 {{\"type\":\"shell\",\"name\":\"构建\",\"command\":\"pnpm build\",\"cwd\":\"\",\"shell\":\"cmd\"}}；可选 type: start/shell/agent/assistant/env/delay/balloon/note。")
        }),
        _ => Err("steps 必须是数组。".into()),
    }
}

fn call_workflow_tool(app: Option<&AppHandle>, state: &McpState, name: &str, args: &Value) -> Result<Value, String> {
    let project_id = resolve_project_id(state, args)?;
    match name {
        "workflow_list" => {
            let list = state.db.list_workflows(&project_id)?;
            let projects = state.db.list_projects()?;
            let pname = projects.iter().find(|p| p.id == project_id).map(|p| p.name.clone()).unwrap_or_default();
            let items: Vec<Value> = list
                .iter()
                .map(|w| {
                    json!({
                        "id": w.id,
                        "name": w.name,
                        "trigger": if w.trigger_type == "schedule" && w.enabled { "schedule" } else { "manual" },
                        "steps": w.steps.len(),
                        "next_run_at": w.next_run_at,
                    })
                })
                .collect();
            Ok(json_bytes(&json!({ "project": pname, "workflows": items })))
        }
        "workflow_get" => {
            let key = args.get("name").or_else(|| args.get("id")).and_then(|v| v.as_str()).unwrap_or_default();
            if key.is_empty() {
                return tool_error("缺少参数 name（工作流名称或 id）。".into());
            }
            let w = find_workflow_by_name_or_id(state, &project_id, key)?
                .ok_or_else(|| format!("工作流「{key}」不存在于该项目。可用 workflow_list 查看。"))?;
            let mut v = wf_public(&w);
            v["graph"] = json!(crate::wf_graph::describe(&w.steps, &w.edges));
            Ok(json_bytes(&v))
        }
        "workflow_create" => {
            let wname = args.get("name").and_then(|v| v.as_str()).unwrap_or_default().trim().to_string();
            if wname.is_empty() {
                return tool_error("缺少参数 name（工作流名称）。".into());
            }
            if find_workflow_by_name_or_id(state, &project_id, &wname)?.is_some() {
                return tool_error(format!("工作流「{wname}」已存在。如需修改请用 workflow_update，或换一个名称。"));
            }
            let steps = match args.get("steps") {
                Some(raw) => parse_steps(raw)?,
                None => Vec::new(),
            };
            let raw_edges = match args.get("edges") {
                Some(raw) if !raw.is_null() => Some(crate::wf_graph::parse_edges(raw, &steps)?),
                _ => None,
            };
            let relayout = args.get("auto_layout").and_then(|v| v.as_bool()).unwrap_or(false);
            let env: std::collections::BTreeMap<String, String> = args
                .get("env")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let schedule: Option<ScheduleConfig> = args.get("schedule").and_then(|v| serde_json::from_value(v.clone()).ok());
            let trigger_type = args.get("trigger_type").and_then(|v| v.as_str()).unwrap_or(if schedule.is_some() { "schedule" } else { "manual" });
            let enabled = args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let description = args.get("description").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let ui_html = args.get("ui_html").and_then(|v| v.as_str()).unwrap_or_default();
            let norm = crate::wf_graph::normalize(steps, raw_edges, relayout)?;
            let (steps, edges) = (norm.steps, norm.edges);
            let w = state.db.create_workflow_with_ui(&project_id, &wname, &description, enabled, trigger_type, schedule.as_ref(), &steps, &env, &edges, ui_html)?;
            if let Some(a) = app {
                let _ = a.emit(
                    "wf://changed",
                    json!({ "projectId": w.project_id, "workflowId": w.id, "action": "created" }),
                );
            }
            Ok(json_bytes(&json!({
                "created": true,
                "auto_adjustments": norm.notes,
                "graph": crate::wf_graph::describe(&w.steps, &w.edges),
                "workflow": wf_public_compact(&w),
            })))
        }
        "workflow_update" => {
            let key = args.get("name").or_else(|| args.get("id")).and_then(|v| v.as_str()).unwrap_or_default();
            if key.is_empty() {
                return tool_error("缺少参数 name（工作流名称或 id）。".into());
            }
            let mut w = find_workflow_by_name_or_id(state, &project_id, key)?
                .ok_or_else(|| format!("工作流「{key}」不存在。"))?;
            if let Some(v) = args.get("new_name").and_then(|v| v.as_str()) {
                w.name = v.to_string();
            }
            if let Some(v) = args.get("description").and_then(|v| v.as_str()) {
                w.description = v.to_string();
            }
            let steps_given = args.get("steps").map(|raw| parse_steps(raw)).transpose()?;
            let relayout = args.get("auto_layout").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut adjustments: Vec<String> = Vec::new();
            let graph_touched = steps_given.is_some() || args.get("edges").is_some() || relayout;
            if graph_touched {
                // 只改连线时，端点索引基于现有 steps（含已有的开始节点）
                let steps = steps_given.unwrap_or_else(|| w.steps.clone());
                let raw_edges = match args.get("edges") {
                    Some(raw) if !raw.is_null() => Some(crate::wf_graph::parse_edges(raw, &steps)?),
                    // 只重排布局：沿用现有连线
                    _ if args.get("steps").is_none() => Some(w.edges.iter().map(|e| (e.from as usize, e.to as usize)).collect()),
                    _ => None,
                };
                let norm = crate::wf_graph::normalize(steps, raw_edges, relayout)?;
                w.steps = norm.steps;
                w.edges = norm.edges;
                adjustments = norm.notes;
            }
            if let Some(raw) = args.get("env") {
                w.env = serde_json::from_value(raw.clone()).map_err(|e| format!("env 格式不正确：{e}"))?;
            }
            if let Some(v) = args.get("ui_html").and_then(|v| v.as_str()) {
                w.ui_html = v.to_string();
            }
            if let Some(raw) = args.get("schedule") {
                w.schedule = serde_json::from_value(raw.clone()).ok();
                if w.schedule.is_some() && w.trigger_type != "schedule" {
                    w.trigger_type = "schedule".into();
                }
            }
            if let Some(v) = args.get("trigger_type").and_then(|v| v.as_str()) {
                w.trigger_type = v.to_string();
            }
            if let Some(v) = args.get("enabled").and_then(|v| v.as_bool()) {
                w.enabled = v;
            }
            let w = state.db.update_workflow(&w)?;
            if let Some(a) = app {
                let _ = a.emit(
                    "wf://changed",
                    json!({ "projectId": w.project_id, "workflowId": w.id, "action": "updated" }),
                );
            }
            Ok(json_bytes(&json!({
                "updated": true,
                "auto_adjustments": adjustments,
                "graph": crate::wf_graph::describe(&w.steps, &w.edges),
                "workflow": wf_public_compact(&w),
            })))
        }
        "workflow_delete" => {
            let key = args.get("name").or_else(|| args.get("id")).and_then(|v| v.as_str()).unwrap_or_default();
            if key.is_empty() {
                return tool_error("缺少参数 name（工作流名称或 id）。".into());
            }
            let w = find_workflow_by_name_or_id(state, &project_id, key)?
                .ok_or_else(|| format!("工作流「{key}」不存在。"))?;
            if let Some(engine) = state.engine.get() {
                engine.stop_workflows(&[w.id.clone()]);
            }
            state.db.delete_workflow(&w.id)?;
            if let Some(a) = app {
                let _ = a.emit(
                    "wf://changed",
                    json!({ "projectId": w.project_id, "workflowId": w.id, "action": "deleted" }),
                );
            }
            Ok(json_bytes(&json!({ "deleted": true, "name": w.name })))
        }
        "workflow_run" => {
            let key = args.get("name").or_else(|| args.get("id")).and_then(|v| v.as_str()).unwrap_or_default();
            if key.is_empty() {
                return tool_error("缺少参数 name（工作流名称或 id）。".into());
            }
            let w = find_workflow_by_name_or_id(state, &project_id, key)?
                .ok_or_else(|| format!("工作流「{key}」不存在。"))?;
            let env_overrides: Option<std::collections::BTreeMap<String, String>> = args
                .get("env")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            if let Some(engine) = state.engine.get() {
                let run_id = engine.run_now_with_env(&w.id, env_overrides)?;
                Ok(json_bytes(&json!({
                    "started": true,
                    "name": w.name,
                    "run_id": run_id,
                    "hint": "用 workflow_run_status 传入 run_id 查看状态与日志（status: running/success/failed/stopped）。",
                })))
            } else {
                tool_error("工作流引擎尚未就绪。".into())
            }
        }
        "workflow_run_status" => {
            let run_id = args.get("run_id").and_then(|v| v.as_str()).unwrap_or_default();
            if run_id.is_empty() {
                return tool_error("缺少参数 run_id（workflow_run 的返回值）。".into());
            }
            let r = state.db.get_run(run_id)?.ok_or_else(|| format!("运行记录 {run_id} 不存在。"))?;
            let tail_lines = args.get("tail_lines").and_then(|v| v.as_u64()).unwrap_or(80).clamp(1, 1000) as usize;
            let lines: Vec<&str> = r.log.lines().collect();
            let tail = lines[lines.len().saturating_sub(tail_lines)..].join("\n");
            Ok(json_bytes(&json!({
                "run_id": r.id,
                "status": r.status,
                "trigger": r.trigger,
                "started_at": r.started_at,
                "finished_at": r.finished_at,
                "log_tail": tail,
                "log_lines_total": lines.len(),
            })))
        }
        _ => tool_error(format!("未知工具 {name}。")),
    }
}

// ---------- 会话绑定（ACP 会话 → 项目 / 共享上下文） ----------

/// 使驾注入给 ACP 会话的 MCP 地址携带的绑定信息。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Binding {
    pub context_id: String,
    pub agent: String,
}

/// 绑定上下文的展示信息（项目名 / 根目录 / 上下文名）。
#[derive(Debug, Clone, Default)]
pub struct BoundInfo {
    pub context_id: String,
    pub context_name: String,
    pub project_name: String,
    pub project_root: String,
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => { out.push(v); i += 3; continue; }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then(|| pct_decode(v).trim().to_string())
    })
}

/// 从 `?ctx=`（兼容 `sharedsession=`）/`agent=` 或 `X-ShiDrive-Context`/`X-ShiDrive-Agent` 头解析绑定。
pub(crate) fn parse_binding(query: &str, hdr_ctx: &str, hdr_agent: &str) -> Option<Binding> {
    let ctx = query_param(query, "ctx")
        .or_else(|| query_param(query, "sharedsession"))
        .filter(|s| !s.is_empty() && s != "1")
        .or_else(|| Some(hdr_ctx.trim().to_string()).filter(|s| !s.is_empty()))?;
    let agent = query_param(query, "agent")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| hdr_agent.trim().to_string());
    Some(Binding { context_id: ctx, agent })
}

pub fn bound_info(db: &Db, context_id: &str) -> Option<BoundInfo> {
    let c = db.get_context_row(context_id)?;
    let project = db.list_projects().ok().and_then(|ps| ps.into_iter().find(|p| p.id == c.project_id));
    Some(BoundInfo {
        context_id: c.id,
        context_name: c.name,
        project_name: project.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| "无项目".into()),
        project_root: project.map(|p| p.root_path).unwrap_or_default(),
    })
}

fn project_label(info: &BoundInfo) -> String {
    if info.project_root.trim().is_empty() {
        format!("「{}」", info.project_name)
    } else {
        format!("「{}」（根目录 {}）", info.project_name, info.project_root)
    }
}

/// 使驾 MCP 的使用约定（initialize.instructions 与首轮注入共用）。
fn usage_rules() -> &'static str {
    "1) 每轮开始先 context_get_version；版本比你读过的新（或本会话还没读过）就 context_get 阅读后再动手。\n\
2) 有产出或分析结论（改了代码、定位了问题、做了决定、用户提出新要求）后，用 context_update 记录：base_version=读到的版本，只传改动的章节，内容精简；纯闲聊可不记。\n\
3) 用户说「X 点提醒我 / 到时执行…」：用 workflow_create 建一次性定时工作流，schedule={\"kind\":\"once\",\"at\":\"YYYY-MM-DD HH:MM\",\"delete_after_run\":true}；提醒用 balloon 节点，执行任务用 shell 或 agent 节点。\n\
4) 发现用户反复使用某条命令（构建、打包、测试、提交等），可简短询问是否加入项目工作流，同意后再 workflow_create；若工作流需要带联动表单或小工具界面，可先调用 ui_theme_get 获取当前主题与规范，再通过 ui_html 提供自定义交互面板。"
}

/// MCP initialize 的 instructions（部分客户端会放进系统提示词）。
pub fn server_instructions(info: &BoundInfo, agent: &str) -> String {
    let agent_line = if agent.is_empty() { String::new() } else { format!("当前 Agent：{agent}。") };
    format!(
        "你在使驾（ShiDrive）中工作：项目{}，共享上下文「{}」（context_id={}）。{agent_line}\n\
本服务的 context_* / workflow_* 工具省略 context_id、project_name 时默认作用于该上下文与项目。\n约定：\n{}",
        project_label(info),
        info.context_name,
        info.context_id,
        usage_rules()
    )
}

/// 会话首轮附加在用户消息后的完整说明。`with_tools`=false 表示该 Agent 未接入使驾 MCP。
pub fn session_brief(info: &BoundInfo, agent: &str, now: &str, with_tools: bool) -> String {
    let agent_line = if agent.is_empty() { String::new() } else { format!("\n- 当前 Agent：{agent}") };
    let head = format!(
        "（以下为使驾自动附加的会话说明，无需回复）\n- 项目：{}\n- 共享上下文：「{}」 context_id={}{agent_line}\n- 当前时间：{now}",
        project_label(info),
        info.context_name,
        info.context_id
    );
    if with_tools {
        format!(
            "{head}\n已接入 MCP 服务 shidrive：context_* / workflow_* 工具省略 context_id、project_name 时默认作用于本上下文与本项目。\n约定：\n{}",
            usage_rules()
        )
    } else {
        format!("{head}\n（本 Agent 未接入使驾 MCP 工具，以上信息仅供参考。）")
    }
}

/// 之后每轮附加的简短提示。
pub fn turn_hint(info: &BoundInfo, now: &str, with_tools: bool) -> String {
    if with_tools {
        format!(
            "（使驾提示）项目「{}」· context_id={} · 时间 {now}：先检查共享上下文（context_get_version），有产出/结论后 context_update 记录。",
            info.project_name, info.context_id
        )
    } else {
        format!("（使驾提示）项目「{}」· 共享上下文「{}」· 时间 {now}", info.project_name, info.context_name)
    }
}

/// 绑定会话时：context_id 不再必填，并在描述里写明默认值。
fn bind_tool_definitions(mut tools: Value, info: &BoundInfo) -> Value {
    let ctx_desc = format!("可省略，默认当前会话绑定的共享上下文 {}", info.context_id);
    let proj_desc = format!("可省略，默认当前项目「{}」", info.project_name);
    if let Some(arr) = tools.as_array_mut() {
        for t in arr.iter_mut() {
            let name = t.get("name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            if name == "workflow_list" {
                t["description"] = Value::String(format!("列出项目的工作流（默认当前项目「{}」，可用 project_name 或 context_id 指定其他项目）", info.project_name));
            }
            let Some(schema) = t.get_mut("inputSchema") else { continue };
            if let Some(req) = schema.get_mut("required").and_then(|r| r.as_array_mut()) {
                req.retain(|v| v.as_str() != Some("context_id"));
            }
            if let Some(props) = schema.get_mut("properties").and_then(|p| p.as_object_mut()) {
                if let Some(p) = props.get_mut("context_id") {
                    p["description"] = Value::String(ctx_desc.clone());
                }
                if let Some(p) = props.get_mut("project_name") {
                    p["description"] = Value::String(proj_desc.clone());
                }
            }
        }
    }
    tools
}

fn is_blank(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    }
}

/// 绑定会话的参数补全：缺省 context_id / 项目 / agent 节点的上下文与类型。
pub(crate) fn apply_binding(b: &Binding, name: &str, args: Value) -> Value {
    let mut args = match args {
        Value::Object(_) => args,
        _ => json!({}),
    };
    let ctx = Value::String(b.context_id.clone());
    if name.starts_with("context_") {
        if is_blank(args.get("context_id")) {
            args["context_id"] = ctx.clone();
        }
        if name == "context_update" && !b.agent.is_empty() && is_blank(args.get("agent_type")) {
            args["agent_type"] = Value::String(b.agent.clone());
        }
    } else if name.starts_with("workflow_") && name != "workflow_run_status" {
        if is_blank(args.get("project_name")) && is_blank(args.get("context_id")) {
            args["context_id"] = ctx.clone();
        }
        if matches!(name, "workflow_create" | "workflow_update") {
            if let Some(steps) = args.get_mut("steps").and_then(|s| s.as_array_mut()) {
                for st in steps.iter_mut() {
                    if st.get("type").and_then(|t| t.as_str()) != Some("agent") || !st.is_object() {
                        continue;
                    }
                    if is_blank(st.get("context_id")) {
                        st["context_id"] = ctx.clone();
                    }
                    if !b.agent.is_empty() && is_blank(st.get("agent_type")) {
                        st["agent_type"] = Value::String(b.agent.clone());
                    }
                }
            }
        }
    }
    args
}

#[cfg(test)]
mod binding_tests {
    use super::*;

    #[test]
    fn parses_binding_from_query_or_header() {
        let b = parse_binding("ctx=abc-1&agent=codex", "", "").unwrap();
        assert_eq!(b, Binding { context_id: "abc-1".into(), agent: "codex".into() });
        assert_eq!(parse_binding("sharedsession=x%2Dy", "", "").unwrap().context_id, "x-y");
        assert_eq!(parse_binding("", "h1", "zcode").unwrap(), Binding { context_id: "h1".into(), agent: "zcode".into() });
        assert!(parse_binding("sharedsession=1", "", "").is_none());
        assert!(parse_binding("", "", "").is_none());
    }

    #[test]
    fn fills_defaults_without_overriding() {
        let b = Binding { context_id: "C".into(), agent: "codex".into() };
        let a = apply_binding(&b, "context_get", json!({}));
        assert_eq!(a["context_id"], "C");
        let a = apply_binding(&b, "context_update", json!({"context_id":"D","base_version":1}));
        assert_eq!(a["context_id"], "D");
        assert_eq!(a["agent_type"], "codex");
        let a = apply_binding(&b, "workflow_list", json!({"project_name":"P"}));
        assert!(a.get("context_id").is_none());
        let a = apply_binding(&b, "workflow_create", json!({"name":"w","steps":[{"type":"agent","prompt":"x"},{"type":"shell","command":"ls"},{"type":"agent","context_id":"E","agent_type":"zcode","prompt":"y"}]}));
        assert_eq!(a["context_id"], "C");
        assert_eq!(a["steps"][0]["context_id"], "C");
        assert_eq!(a["steps"][0]["agent_type"], "codex");
        assert!(a["steps"][1].get("context_id").is_none());
        assert_eq!(a["steps"][2]["context_id"], "E");
        assert_eq!(a["steps"][2]["agent_type"], "zcode");
        let a = apply_binding(&b, "workflow_run_status", json!({"run_id":"r"}));
        assert!(a.get("context_id").is_none());
    }

    #[test]
    fn bound_definitions_drop_required_context() {
        let info = BoundInfo { context_id: "C".into(), context_name: "主".into(), project_name: "P".into(), project_root: "D:/p".into() };
        let tools = bind_tool_definitions(tool_definitions(), &info);
        for t in tools.as_array().unwrap() {
            let req = t["inputSchema"].get("required").and_then(|r| r.as_array()).cloned().unwrap_or_default();
            assert!(!req.iter().any(|v| v == "context_id"), "{}", t["name"]);
        }
        let brief = session_brief(&info, "codex", "2025-01-01 09:00", true);
        assert!(brief.contains("context_id=C") && brief.contains("delete_after_run"));
    }
}

#[cfg(test)]
mod escape_tests {
    use super::*;

    #[test]
    fn restores_escapes_swallowed_inside_paths() {
        assert_eq!(repair_escapes("目录 D:\tools\\tauri"), "目录 D:\\tools\\tauri");
        assert_eq!(repair_escapes("D:play\test"), "D:play\\test");
        assert_eq!(repair_escapes("D:\\play\tmp"), "D:\\play\\tmp");
        assert_eq!(repair_escapes("D:\\play\nodes\\x"), "D:\\play\\nodes\\x");
        assert_eq!(repair_escapes("C:\\x\repo"), "C:\\x\\repo");
        assert_eq!(repair_escapes("a\u{8}in"), "a\\bin");
        assert_eq!(repair_escapes("D:\\x\u{c}oo"), "D:\\x\\foo");
    }

    #[test]
    fn keeps_real_whitespace() {
        let text = "第一行\n第二行\n\t缩进\n- D:\\a\\b.rs\n- 下一条\r\n结束";
        assert_eq!(repair_escapes(text), text);
        assert_eq!(repair_escapes("路径 D:\\a\nNext"), "路径 D:\\a\nNext");
        assert_eq!(repair_escapes("普通句子。\nabc"), "普通句子。\nabc");
    }

    #[test]
    fn files_are_always_repaired() {
        assert_eq!(repair_path("src\test.rs"), "src\\test.rs");
        assert_eq!(repair_path(" app\nav.ts "), "app\\nav.ts");
    }
}

#[cfg(test)]
mod assistant_tests {
    use super::*;

    #[test]
    fn assistant_tools_cover_everything() {
        let t = assistant_tool_definitions();
        let names: Vec<&str> = t.as_array().unwrap().iter().filter_map(|x| x["name"].as_str()).collect();
        for k in KNOWN_TOOLS { assert!(names.contains(&k), "{k}"); }
        for k in ["shidrive_overview", "assistant_schedule_create", "assistant_schedule_list", "assistant_schedule_cancel"] { assert!(names.contains(&k), "{k}"); }
        let f = assistant_function_tools();
        let f = f.as_array().unwrap();
        assert_eq!(f.len(), names.len());
        assert!(f.iter().all(|x| x["type"] == "function" && x["function"]["parameters"]["type"] == "object"));
        assert!(!tool_definitions().as_array().unwrap().iter().any(|x| x["name"] == "assistant_schedule_create"));
    }

    #[test]
    fn ui_theme_get_and_workflow_ui_html_tools_work() {
        let db = Arc::new(Db::open(std::path::Path::new(":memory:")).unwrap());
        db.set_setting("ui.theme", r##"{"preset":"light","accent":"#268f78","radius":10,"font_size":14}"##).unwrap();
        db.set_setting("ui.skin", "paper").unwrap();
        let state = McpState {
            db: db.clone(),
            engine: std::sync::OnceLock::new(),
            commit_lock: std::sync::Mutex::new(()),
        };
        let theme_raw = call_ui_theme_get(&state).unwrap();
        let theme_val: Value = serde_json::from_str(theme_raw.as_str().unwrap()).unwrap();
        assert_eq!(theme_val["skin"], "paper");
        assert_eq!(theme_val["theme"]["preset"], "light");
        assert!(theme_val["workflow_ui_guide"]["js_bridge"].is_object());

        let created = call_workflow_tool(
            None,
            &state,
            "workflow_create",
            &json!({
                "name": "tool-wf",
                "steps": [{ "type": "shell", "command": "echo hi", "shell": "cmd" }],
                "ui_html": "<button id='go'>Run</button>"
            }),
        )
        .unwrap();
        let created_v: Value = serde_json::from_str(created.as_str().unwrap()).unwrap();
        assert_eq!(created_v["workflow"]["ui_html"], "<button id='go'>Run</button>");

        let updated = call_workflow_tool(
            None,
            &state,
            "workflow_update",
            &json!({
                "name": "tool-wf",
                "ui_html": "<button id='go'>Run v2</button>"
            }),
        )
        .unwrap();
        let updated_v: Value = serde_json::from_str(updated.as_str().unwrap()).unwrap();
        assert_eq!(updated_v["workflow"]["ui_html"], "<button id='go'>Run v2</button>");
    }
}
