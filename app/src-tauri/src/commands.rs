//! All Tauri commands exposed to the frontend.

use serde_json::Value;
use tauri::State;

use crate::db::Db;
use crate::engine::Engine;
use crate::manager::AgentManager;
use crate::models::*;
use crate::fsops;

type DbState<'a> = State<'a, std::sync::Arc<Db>>;
type AgentsState<'a> = State<'a, std::sync::Arc<AgentManager>>;
type EngineState<'a> = State<'a, std::sync::Arc<Engine>>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ---------- projects ----------

#[tauri::command]
pub async fn projects_list(db: DbState<'_>) -> Result<Vec<Project>, String> {
    db.list_projects().map_err(err)
}

#[tauri::command]
pub async fn projects_create(db: DbState<'_>, name: String, root_path: String, description: String) -> Result<Project, String> {
    if name.trim().is_empty() {
        return Err("项目名称不能为空".into());
    }
    if !root_path.trim().is_empty() && !std::path::Path::new(root_path.trim()).exists() {
        return Err(format!("目录不存在：{root_path}"));
    }
    db.create_project(name.trim(), &root_path, &description).map_err(err)
}

#[tauri::command]
pub async fn projects_update(db: DbState<'_>, id: String, name: String, root_path: String, description: String) -> Result<(), String> {
    db.update_project(&id, &name, &root_path, &description).map_err(err)
}

/// Delete a project. Policy: in-flight runs of its workflows are stopped first
/// (best effort, same as the ■ button), then contexts / bindings / chat history /
/// shared-context commits / workflows / run history / remote authorizations are
/// removed in one transaction — matching what the confirmation dialog promises.
#[tauri::command]
pub async fn projects_delete(engine: EngineState<'_>, id: String) -> Result<crate::db::ProjectCleanup, String> {
    if id == crate::models::NO_PROJECT_ID {
        return Err("「无项目」为内置项目，不可删除".into());
    }
    let workflow_ids = engine.db.project_workflow_ids(&id)?;
    let stopped = engine.stop_workflows(&workflow_ids);
    let cleanup = engine.db.delete_project(&id).map_err(err)?;
    log::info!(
        "project {id} deleted: {} contexts, {} workflows ({stopped} running stopped), {} remote grants removed, {} oauth tokens revoked",
        cleanup.contexts, cleanup.workflows, cleanup.grants, cleanup.tokens_revoked
    );
    Ok(cleanup)
}

// ---------- contexts ----------

#[tauri::command]
pub async fn contexts_list(db: DbState<'_>, project_id: String) -> Result<Vec<Context>, String> {
    db.list_contexts(&project_id).map_err(err)
}

#[tauri::command]
pub async fn contexts_create(db: DbState<'_>, project_id: String, name: String) -> Result<Context, String> {
    if name.trim().is_empty() {
        return Err("上下文名称不能为空".into());
    }
    db.create_context(&project_id, name.trim()).map_err(err)
}

/// UI edits of overview / constraints are shared-context versions too, so an
/// agent that read an older version is told to re-read instead of silently
/// replacing what the user typed.
#[tauri::command]
pub async fn contexts_update(app: tauri::AppHandle, db: DbState<'_>, id: String, name: String, overview: String, constraints: String) -> Result<(), String> {
    if let Some(commit) = db.update_context_committed(&id, &name, &overview, &constraints).map_err(err)? {
        emit_sc_commit(&app, &commit);
    }
    Ok(())
}

#[tauri::command]
pub async fn contexts_delete(db: DbState<'_>, id: String) -> Result<(), String> {
    db.delete_context(&id).map_err(err)
}

// ---------- context entries ----------

#[tauri::command]
pub async fn context_entries_list(db: DbState<'_>, context_id: String) -> Result<Vec<ContextEntry>, String> {
    db.list_entries(&context_id).map_err(err)
}

#[tauri::command]
pub async fn context_entry_add(app: tauri::AppHandle, db: DbState<'_>, context_id: String, kind: String, content: String) -> Result<ContextEntry, String> {
    if !["todo", "progress", "decision", "note"].contains(&kind.as_str()) {
        return Err(format!("未知的条目类型：{kind}"));
    }
    let (entry, commit) = db.add_entry_committed(&context_id, &kind, &content).map_err(err)?;
    emit_sc_commit(&app, &commit);
    Ok(entry)
}

#[tauri::command]
pub async fn context_entry_update(app: tauri::AppHandle, db: DbState<'_>, id: String, content: String, status: String) -> Result<(), String> {
    if let Some(commit) = db.update_entry_committed(&id, &content, &status).map_err(err)? {
        emit_sc_commit(&app, &commit);
    }
    Ok(())
}

#[tauri::command]
pub async fn context_entry_delete(app: tauri::AppHandle, db: DbState<'_>, id: String) -> Result<(), String> {
    if let Some(commit) = db.delete_entry_committed(&id).map_err(err)? {
        emit_sc_commit(&app, &commit);
    }
    Ok(())
}

fn emit_sc_commit(app: &tauri::AppHandle, commit: &ScCommit) {
    use tauri::Emitter;
    let _ = app.emit(
        "sc://commit",
        serde_json::json!({ "contextId": commit.context_id, "seq": commit.seq, "summary": commit.summary, "agent": commit.agent_type }),
    );
}

/// 共享上下文提交历史（版本列表，含快照与涉及文件）。
#[tauri::command]
pub async fn context_commits_list(db: DbState<'_>, context_id: String, limit: Option<i64>) -> Result<Vec<ScCommit>, String> {
    db.sc_list_commits(&context_id, limit.unwrap_or(50)).map_err(err)
}

// ---------- bindings & chat ----------

#[tauri::command]
pub async fn binding_get(agents: AgentsState<'_>, context_id: String, agent_type: String) -> Result<Option<AgentBinding>, String> {
    agents.reconcile_binding_if_stale(&context_id, &agent_type).await.map_err(err)
}

#[tauri::command]
pub async fn binding_unbind(agents: AgentsState<'_>, context_id: String, agent_type: String) -> Result<(), String> {
    agents.unbind(&context_id, &agent_type).await
}

// ---------- ACP ----------

#[tauri::command]
pub async fn acp_status(agents: AgentsState<'_>, agent_type: String) -> Result<String, String> {
    Ok(agents.status(&agent_type).await)
}

#[tauri::command]
pub async fn acp_connect(agents: AgentsState<'_>, agent_type: String) -> Result<Value, String> {
    let conn = agents.ensure_connected(&agent_type).await?;
    let info = conn.agent_info.lock().unwrap().clone();
    Ok(info)
}

#[tauri::command]
pub async fn acp_disconnect(agents: AgentsState<'_>, agent_type: String) -> Result<(), String> {
    agents.disconnect(&agent_type).await;
    Ok(())
}

#[tauri::command]
pub async fn acp_session_new(agents: AgentsState<'_>, context: Context, agent_type: String, fresh: Option<bool>) -> Result<String, String> {
    if fresh.unwrap_or(false) { return agents.create_fresh_session(&context, &agent_type).await; }
    // Without fresh, preserve the historical resume behavior.
    let (conn, sid) = agents.ensure_session(&context, &agent_type).await?;
    let _ = conn;
    Ok(sid)
}

/// 重新扫描 DeepSeek Harness Desktop（忽略缓存）。返回检测到的 dsh.cmd。
#[tauri::command]
pub async fn deepseek_redetect() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        crate::agents::detect_deepseek_desktop(true).map(|p| p.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| format!("检测任务失败: {e}"))
}

/// 切换 DeepSeek 接入方式（acp | dsh | harness），并断开旧连接以便下次按新方式启动。
#[tauri::command]
pub async fn deepseek_set_source(agents: AgentsState<'_>, db: DbState<'_>, mode: String) -> Result<(), String> {
    if !matches!(mode.as_str(), "acp" | "dsh" | "harness") {
        return Err(format!("未知的 DeepSeek 接入方式：{mode}"));
    }
    db.set_setting(crate::agents::DEEPSEEK_SOURCE_KEY, &mode)?;
    agents.disconnect("deepseek").await;
    Ok(())
}

/// 把用户选择 / 输入的路径解析为 dsh.cmd（安装根、子目录、上级目录、exe 或 dsh.cmd 均可）。
#[tauri::command]
pub async fn deepseek_resolve_dsh(path: String) -> Result<String, String> {
    let input = std::path::PathBuf::from(path.trim().trim_matches('"'));
    tauri::async_runtime::spawn_blocking(move || {
        crate::agents::resolve_dsh_path(&input)
            .map(|p| p.to_string_lossy().to_string())
            .ok_or_else(|| format!(
                "在「{}」中没有找到 dsh.cmd。请选择 DeepSeek Harness 的安装目录（包含 DeepSeek Harness.exe 与 resources 文件夹）。",
                input.display()
            ))
    })
    .await
    .map_err(|e| format!("解析任务失败: {e}"))?
}

/// 系统原生文件夹选择器（Windows 资源管理器风格），以当前窗口为父窗口。取消返回 None。
#[tauri::command]
pub async fn pick_folder(window: tauri::WebviewWindow, title: Option<String>, initial: Option<String>) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(move || {
            let mut dlg = rfd::FileDialog::new().set_parent(&window);
            if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
                dlg = dlg.set_title(t);
            }
            // 初始目录：给的是文件就取其所在目录；不存在则逐级向上找到存在的目录。
            if let Some(init) = initial.filter(|s| !s.trim().is_empty()) {
                let p = std::path::PathBuf::from(init.trim().trim_matches('"'));
                if let Some(dir) = p.ancestors().find(|a| a.is_dir()) {
                    dlg = dlg.set_directory(dir);
                }
            }
            dlg.pick_folder().map(|p| p.to_string_lossy().to_string())
        })
        .await
        .map_err(|e| format!("打开文件夹选择器失败: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = (window, title, initial);
        Err("文件夹选择器仅支持 Windows".into())
    }
}

/// 打开交互式 pi 终端（/login、配置模型提供商）。
#[tauri::command]
pub async fn acp_pi_login(agents: AgentsState<'_>, cwd: Option<String>) -> Result<(), String> {
    agents.open_pi_login(cwd).await
}

/// 下载并安装 yuaotian/antigravity-proxy CLI 代理包装器（agy-acp-proxy.exe + antigravity_proxy.dll）。
#[tauri::command]
pub async fn acp_antigravity_proxy_install(agents: AgentsState<'_>, db: DbState<'_>) -> Result<String, String> {
    agents.disconnect("antigravity").await;
    let manual = agents.override_for("antigravity").await;
    let proxy = crate::agy_proxy::effective_antigravity_proxy(&db, &manual);
    tauri::async_runtime::spawn_blocking(move || crate::agy_proxy::install_wrapper(proxy.as_deref()))
        .await
        .map_err(|e| format!("安装代理组件任务失败: {e}"))?
}

/// 在新的 CMD 窗口中启动 `agy login`（自动走配置的代理与 agy-acp-proxy 包装器）。
#[tauri::command]
pub async fn acp_antigravity_login(agents: AgentsState<'_>) -> Result<(), String> {
    agents.open_antigravity_login().await
}

/// 查询 Antigravity 账号配额/额度（调用 `agy usage --json`，自动走代理）。
#[tauri::command]
pub async fn acp_antigravity_usage(agents: AgentsState<'_>) -> Result<Value, String> {
    agents.antigravity_usage().await
}

#[tauri::command]
pub async fn acp_deepseek_new(agents: AgentsState<'_>, context: Context) -> Result<String, String> {
    agents.create_fresh_deepseek_session(&context).await
}

#[tauri::command]
pub async fn acp_prompt(
    agents: AgentsState<'_>,
    context: Context,
    agent_type: String,
    text: String,
    images: Option<Vec<PromptImage>>,
    request_id: Option<String>,
) -> Result<Value, String> {
    if text.trim().is_empty() && images.as_ref().map_or(true, |i| i.is_empty()) {
        return Err("消息不能为空".into());
    }
    // 网站接入同步：桌面端发出的消息也推给网页端（网页端据此显示用户气泡）
    {
        use tauri::Emitter as _;
        let _ = agents.app.emit("chat://prompt", serde_json::json!({
            "contextId": context.id, "agentType": agent_type, "text": text, "origin": "desktop",
            "requestId": request_id, "images": images.as_ref().map_or(0, |i| i.len()),
            "time": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        }));
    }
    agents.prompt_from_ui(&context, &agent_type, &text, &images.unwrap_or_default(), request_id.as_deref()).await
}

#[tauri::command]
pub async fn acp_cancel(agents: AgentsState<'_>, context_id: String, agent_type: String) -> Result<bool, String> {
    agents.cancel(&context_id, &agent_type).await
}

#[tauri::command]
pub async fn acp_steer(agents: AgentsState<'_>, context_id: String, agent_type: String, text: String) -> Result<bool, String> {
    agents.steer(&context_id, &agent_type, &text).await
}

#[tauri::command]
pub async fn acp_set_mode(agents: AgentsState<'_>, context_id: String, agent_type: String, mode_id: String) -> Result<(), String> {
    agents.set_mode(&context_id, &agent_type, &mode_id).await
}

#[tauri::command]
pub async fn acp_set_config_option(
    agents: AgentsState<'_>,
    context_id: String,
    agent_type: String,
    option_id: String,
    value: Value,
    expected_session_id: Option<String>,
) -> Result<(), String> {
    agents.set_config_option(&context_id, &agent_type, &option_id, value, expected_session_id.as_deref()).await
}

#[tauri::command]
pub async fn acp_respond_permission(agents: AgentsState<'_>, request_id: String, option_id: String) -> Result<(), String> {
    agents.respond_permission(&request_id, option_id).await
}

/// 用户对 elicitation/create 的应答：{ action: accept|decline|cancel, content?: {...} }
#[tauri::command]
pub async fn acp_respond_elicitation(
    agents: AgentsState<'_>,
    request_id: String,
    response: serde_json::Value,
) -> Result<(), String> {
    agents.respond_elicitation(&request_id, response).await
}

/// Historical sessions known to the adapter (for the 绑定历史会话 dialog).
#[tauri::command]
pub async fn acp_sessions_list(agents: AgentsState<'_>, agent_type: String) -> Result<Vec<SessionInfo>, String> {
    agents.list_sessions(&agent_type).await
}

/// Bind an existing adapter session to a context and return the replayed transcript.
/// `silent` marks an automatic background refresh (no history-loaded toast flow).
#[tauri::command]
pub async fn acp_session_bind(
    agents: AgentsState<'_>,
    context: Context,
    agent_type: String,
    session_id: String,
    title: Option<String>,
    silent: Option<bool>,
) -> Result<Vec<ReplayRow>, String> {
    agents
        .bind_session(&context, &agent_type, &session_id, title.as_deref(), silent.unwrap_or(false))
        .await
}

/// All agent bindings across projects (for the 会话管理 panel).
#[tauri::command]
pub async fn bindings_all(agents: AgentsState<'_>, db: DbState<'_>) -> Result<Vec<BindingInfo>, String> {
    agents.reconcile_all_stale_bindings().await;
    db.bindings_list_all().map_err(err)
}

#[tauri::command]
pub async fn binding_set_title(agents: AgentsState<'_>, context_id: String, agent_type: String, title: String) -> Result<(), String> {
    agents.set_binding_title(&context_id, &agent_type, &title).await
}

#[tauri::command]
pub async fn binding_set_model(db: DbState<'_>, context_id: String, agent_type: String, model: String) -> Result<(), String> {
    db.set_binding_model(&context_id, &agent_type, &model).map_err(err)
}

#[tauri::command]
pub async fn workflow_move(db: DbState<'_>, id: String, dir: i64) -> Result<(), String> {
    db.workflow_move(&id, dir).map_err(err)
}

/// All contexts of all projects with project names (for pickers).
#[tauri::command]
pub async fn contexts_all(db: DbState<'_>) -> Result<Vec<(Context, String)>, String> {
    db.all_contexts().map_err(err)
}

/// Currently running workflow runs (for the 运行中任务 panel).
#[tauri::command]
pub async fn active_runs(engine: EngineState<'_>) -> Result<Vec<(String, String, String, String)>, String> {
    Ok(engine.active_runs())
}

// ---------- files ----------

#[tauri::command]
pub async fn fs_list(path: String) -> Result<Vec<fsops::DirEntryInfo>, String> {
    fsops::list_dir(&path)
}

#[tauri::command]
pub async fn fs_read(path: String) -> Result<(String, bool), String> {
    fsops::read_file(&path)
}

#[tauri::command]
pub async fn fs_read_image(path: String) -> Result<(String, String, u64), String> {
    tokio::task::spawn_blocking(move || fsops::read_image(&path))
        .await
        .map_err(|e| format!("读取图片任务失败: {e}"))?
}

#[tauri::command]
pub async fn fs_write(path: String, content: String) -> Result<(), String> {
    fsops::write_file(&path, &content)
}

#[tauri::command]
pub async fn fs_create_file(path: String) -> Result<(), String> {
    fsops::create_file(&path)
}

#[tauri::command]
pub async fn fs_create_dir(path: String) -> Result<(), String> {
    fsops::create_dir(&path)
}

#[tauri::command]
pub async fn fs_rename(from: String, to: String) -> Result<(), String> {
    fsops::rename_path(&from, &to)
}

#[tauri::command]
pub async fn fs_delete(path: String) -> Result<(), String> {
    fsops::delete_path(&path)
}

#[tauri::command]
pub async fn fs_open_explorer(path: String) -> Result<(), String> {
    fsops::open_in_explorer(&path)
}

#[tauri::command]
pub async fn fs_open_terminal(path: String) -> Result<(), String> {
    fsops::open_in_terminal(&path)
}

#[tauri::command]
pub async fn fs_open_cmd(path: String) -> Result<(), String> {
    fsops::open_in_cmd(&path)
}

#[tauri::command]
pub async fn fs_open_default(path: String) -> Result<(), String> {
    fsops::open_default(&path)
}

#[tauri::command]
/// 读取会话的本地聊天记录 JSON（无记录返回空串）。
pub async fn chat_store_get(db: DbState<'_>, key: String) -> Result<String, String> {
    Ok(db.inner().chat_store_get(&key)?.unwrap_or_default())
}

/// 覆盖写入会话的本地聊天记录 JSON。
#[tauri::command]
pub async fn chat_store_set(db: DbState<'_>, key: String, itemsJson: String) -> Result<(), String> {
    db.inner().chat_store_set(&key, &itemsJson)
}

/// 删除会话的本地聊天记录。
#[tauri::command]
pub async fn chat_store_delete(db: DbState<'_>, key: String) -> Result<(), String> {
    db.inner().chat_store_delete(&key)
}

#[tauri::command]
pub async fn fs_desktop_dir() -> Result<String, String> {
    fsops::desktop_dir()
}

#[tauri::command]
pub async fn fs_copy_to_clipboard(paths: Vec<String>) -> Result<(), String> {
    fsops::copy_to_clipboard(&paths)
}

#[tauri::command]
pub async fn fs_paste_from_clipboard(dest_dir: String) -> Result<(), String> {
    fsops::paste_from_clipboard(&dest_dir)
}

// ---------- workflows ----------

#[tauri::command]
pub async fn workflows_list(db: DbState<'_>, project_id: String) -> Result<Vec<Workflow>, String> {
    db.list_workflows(&project_id).map_err(err)
}

#[tauri::command]
pub async fn workflow_create(
    db: DbState<'_>,
    project_id: String,
    name: String,
    description: String,
    enabled: bool,
    trigger_type: String,
    schedule: Option<ScheduleConfig>,
    steps: Vec<WorkflowStep>,
    env: Option<std::collections::BTreeMap<String, String>>,
    edges: Option<Vec<Edge>>,
    ui_html: Option<String>,
) -> Result<Workflow, String> {
    if name.trim().is_empty() {
        return Err("工作流名称不能为空".into());
    }
    // schedule validation (format, completeness, future occurrence) lives in Db::create_workflow_with_ui
    db.create_workflow_with_ui(
        &project_id,
        name.trim(),
        &description,
        enabled,
        &trigger_type,
        schedule.as_ref(),
        &steps,
        &env.unwrap_or_default(),
        &edges.unwrap_or_default(),
        ui_html.as_deref().unwrap_or(""),
    )
    .map_err(err)
}

/// Save user-editable fields. Runtime fields in the payload (`last_run_at` /
/// `next_run_at`) are ignored; the scheduler owns them and `Db::update_workflow`
/// re-arms `next_run_at` only when the trigger configuration changed. The stored
/// row is returned so the editor can display the new slot without a full reload.
#[tauri::command]
pub async fn workflow_update(engine: EngineState<'_>, workflow: Workflow) -> Result<Workflow, String> {
    if workflow.name.trim().is_empty() {
        return Err("工作流名称不能为空".into());
    }
    engine.db.update_workflow(&workflow).map_err(err)
}

#[tauri::command]
pub async fn workflow_delete(db: DbState<'_>, id: String) -> Result<(), String> {
    db.delete_workflow(&id).map_err(err)
}

#[tauri::command]
pub async fn workflow_run(
    engine: EngineState<'_>,
    id: String,
    env_overrides: Option<std::collections::BTreeMap<String, String>>,
) -> Result<(), String> {
    engine.run_now_with_env(&id, env_overrides).map(|_| ())
}

#[tauri::command]
pub async fn workflow_stop(engine: EngineState<'_>, run_id: String) -> Result<(), String> {
    engine.stop_run(&run_id);
    Ok(())
}

#[tauri::command]
pub async fn runs_list(db: DbState<'_>, workflow_id: String, limit: Option<i64>) -> Result<Vec<WorkflowRun>, String> {
    db.list_runs(&workflow_id, limit.unwrap_or(crate::db::MAX_RUNS_PER_WORKFLOW).clamp(1, crate::db::MAX_RUNS_PER_WORKFLOW)).map_err(err)
}

// ---------- settings ----------

#[tauri::command]
pub async fn settings_get(db: DbState<'_>, key: String) -> Result<Option<String>, String> {
    db.get_setting(&key).map_err(err)
}

#[tauri::command]
pub async fn settings_set(app: tauri::AppHandle, db: DbState<'_>, key: String, value: String) -> Result<(), String> {
    db.set_setting(&key, &value).map_err(err)?;
    if key == crate::power::SETTING_PREVENT_SLEEP {
        if let Some(sleep) = tauri::Manager::try_state::<std::sync::Arc<crate::power::SleepInhibitor>>(&app) {
            sleep.set_enabled(value != "0");
        }
    }
    Ok(())
}

/// Agent 注册表与环境状态（设置页）。
#[tauri::command]
pub async fn agents_registry(agents: AgentsState<'_>) -> Result<Vec<crate::agents::AgentEnvStatus>, String> {
    let db = agents.db.clone();
    let tools = agents.tools.clone();
    tauri::async_runtime::spawn_blocking(move || crate::agents::registry_status(&db, &tools))
        .await
        .map_err(|e| format!("读取 Agent 状态失败: {e}"))
}

/// 启用顺序（会话页 tab 顺序）。
#[tauri::command]
pub async fn agents_enabled_get(agents: AgentsState<'_>) -> Result<Vec<String>, String> {
    Ok(crate::agents::enabled_agents(&agents.db))
}

#[tauri::command]
pub async fn agents_enabled_set(agents: AgentsState<'_>, ids: Vec<String>) -> Result<(), String> {
    let before = crate::agents::enabled_agents(&agents.db);
    for id in &before {
        if !ids.contains(id) {
            agents.disconnect(id).await;
        }
    }
    crate::agents::set_enabled_agents(&agents.db, &ids)
}

/// 安装 npm 适配器（托管目录 / .tools/acp）。
#[tauri::command]
pub async fn agents_bootstrap(agents: AgentsState<'_>, db: DbState<'_>, id: String) -> Result<String, String> {
    let sp = crate::agents::spec(&id).ok_or_else(|| format!("未知的 Agent：{id}"))?;
    let pkg = sp.npm.as_ref().ok_or_else(|| format!("{} 无需安装适配器（二进制发行，请手动配置命令）。", sp.name))?;
    // 代理仅作用于这次 npm 安装子进程（不影响工作流 / ACP / MCP）
    let proxy = db
        .get_setting("network.proxy")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut pkg = pkg.as_str().to_owned();
    // 升级 / 重装前先断开该适配器的旧连接（释放 Windows 文件锁，确保下次自动以新版本启动）
    agents.disconnect(&id).await;
    if id == "deepseek" {
        // 安装当前选择方式对应的包（三方 ACP / 官方完整包）；dsh.cmd 方式无需安装。
        let mode = crate::agents::deepseek_source(&Default::default(), crate::agents::deepseek_mode_setting(&db).as_deref()).mode;
        pkg = crate::agents::deepseek_mode_package(&mode)
            .ok_or("当前 DeepSeek 方式为本地 dsh.cmd，无需安装")?
            .to_owned();
    }
    // 只有官方完整包需要 ACP 建会话自检（原生依赖懒加载）。
    let deepseek = pkg == "@deepseek-ai/dsh";
    let tools = agents.tools.clone();
    let installed = tauri::async_runtime::spawn_blocking(move || {
        crate::agents::bootstrap_adapter(&tools, &pkg, proxy.as_deref())
    }).await.map_err(|e| format!("安装任务失败: {e}"))??;
    if deepseek {
        let script = crate::agents::deepseek_install_candidate()
            .ok_or("DeepSeek npm 安装后找不到 dsh 入口，未标记就绪")?;
        agents.probe_deepseek_adapter(&script).await.map_err(|e| {
            format!("DeepSeek 安装未通过 ACP 建会话自检，未标记就绪：{e}。请检查 npm 输出、原生依赖和数据目录权限。")
        })?;
        crate::agents::mark_deepseek_verified()?;
    }
    // 版本升级后清理旧版能力缓存（模型 / 配置选项列表），避免沿用旧版参数导致 -32602
    let _ = db.set_setting(&format!("caps.{id}"), "");
    {
        use tauri::Emitter as _;
        let _ = agents.app.emit("acp://caps-invalidated", serde_json::json!({ "agentType": id }));
    }
    Ok(installed)
}

#[tauri::command]
pub async fn setup_status(agents: AgentsState<'_>) -> Result<SetupStatus, String> {
    let mgr = agents.inner().clone();
    tauri::async_runtime::spawn_blocking(move || mgr.setup_status())
        .await
        .map_err(|e| format!("读取环境状态失败: {e}"))
}

/// Import a bounded skin package into the skin store.
#[tauri::command]
pub async fn skin_import(path: String) -> Result<serde_json::Value, String> {
    let root = crate::skins::root()?;
    tauri::async_runtime::spawn_blocking(move || crate::skins::import(&root, std::path::Path::new(&path)))
        .await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn skins_list() -> Result<Vec<serde_json::Value>, String> {
    let root = crate::skins::root()?;
    tauri::async_runtime::spawn_blocking(move || crate::skins::list(&root))
        .await.map_err(|e| e.to_string())?
}

/// Import a skin package the frontend already holds in memory (file picker / HTML5 drop:
/// WebView2 never exposes the picked file's path). The zip travels as the raw request body.
#[tauri::command]
pub async fn skin_import_bytes(request: tauri::ipc::Request<'_>) -> Result<serde_json::Value, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("皮肤包必须以二进制请求体发送".into());
    };
    let bytes = bytes.clone();
    let root = crate::skins::root()?;
    tauri::async_runtime::spawn_blocking(move || crate::skins::import_bytes(&root, &bytes))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn skin_delete(id: String) -> Result<(), String> {
    let root = crate::skins::root()?;
    tauri::async_runtime::spawn_blocking(move || crate::skins::delete(&root, &id))
        .await
        .map_err(|e| e.to_string())?
}

/// Raw image bytes of a declared skin asset (the frontend builds a blob: URL from them).
#[tauri::command]
pub async fn skin_asset_read(skin_dir: String, file: String) -> Result<tauri::ipc::Response, String> {
    let root = crate::skins::root()?;
    let (_mime, bytes) = tauri::async_runtime::spawn_blocking(move || crate::skins::asset_bytes(&root, &skin_dir, &file))
        .await
        .map_err(|e| e.to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn skin_asset_data(skin_dir: String, file: String) -> Result<String, String> {
    let root = crate::skins::root()?;
    tauri::async_runtime::spawn_blocking(move || crate::skins::asset(&root, &skin_dir, &file))
        .await.map_err(|e| e.to_string())?
}

// ---------- 外部编程接入（MCP） ----------

type RemoteState<'a> = tauri::State<'a, crate::remote_mcp::RemoteManager>;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStartOpts {
    #[serde(default = "default_listen_host", alias = "listen_host")]
    listen_host: String,
    #[serde(default = "default_port")]
    port: i64,
    #[serde(default, alias = "quick_tunnel")]
    quick_tunnel: bool,
}
fn default_listen_host() -> String { "0.0.0.0".into() }
fn default_port() -> i64 { 51688 }

#[tauri::command]
pub async fn remote_mcp_start(
    app: tauri::AppHandle,
    remote: RemoteState<'_>,
    db: DbState<'_>,
    engine: EngineState<'_>,
    oauth: tauri::State<'_, std::sync::Arc<crate::remote_oauth::OAuthState>>,
    opts: Option<RemoteStartOpts>,
) -> Result<(), String> {
    let o = opts.unwrap_or(RemoteStartOpts {
        listen_host: default_listen_host(),
        port: default_port(),
        quick_tunnel: false,
    });
    let port = u16::try_from(o.port.clamp(1, 65535)).map_err(|_| "端口超出范围")?;
    remote.start(
        app,
        db.inner().clone(),
        engine.inner().clone(),
        &o.listen_host,
        port,
        o.quick_tunnel,
        oauth.inner().clone(),
    )
}

/// 运行中单独启动 Quick Tunnel（切换接入方式为 Cloudflare 时调用；幂等）。
#[tauri::command]
pub async fn remote_tunnel_start(
    app: tauri::AppHandle,
    remote: RemoteState<'_>,
    db: DbState<'_>,
) -> Result<(), String> {
    remote.tunnel_start(app, db.inner().clone())
}

/// 运行中单独停止 Quick Tunnel 并清空地址（切回自定义地址时调用）。
#[tauri::command]
pub async fn remote_tunnel_stop(remote: RemoteState<'_>) -> Result<(), String> {
    remote.tunnel_stop();
    Ok(())
}

#[tauri::command]
pub async fn remote_mcp_stop(remote: RemoteState<'_>) -> Result<(), String> {
    remote.stop();
    Ok(())
}

#[tauri::command]
pub async fn remote_mcp_status(remote: RemoteState<'_>, db: DbState<'_>) -> Result<crate::remote_mcp::RemoteStatus, String> {
    Ok(remote.status(db.inner()))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteGrantInputPayload {
    pub project_id: String,
    pub project_name: String,
    pub project_root: String,
    pub context_id: Option<String>,
    pub context_name: Option<String>,
    #[serde(default)]
    pub context_enabled: bool,
    #[serde(default)]
    pub fs_write: bool,
    #[serde(default)]
    pub exec_allowed: bool,
}

#[tauri::command]
pub async fn remote_grants_list(db: DbState<'_>) -> Result<serde_json::Value, String> {
    let grants = crate::remote_mcp::grants_list(db.inner())?;
    serde_json::to_value(grants).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn remote_grant_create(db: DbState<'_>, input: RemoteGrantInputPayload) -> Result<serde_json::Value, String> {
    let input = crate::remote_mcp::RemoteGrantInput {
        project_id: input.project_id,
        project_name: input.project_name,
        project_root: input.project_root,
        context_id: input.context_id,
        context_name: input.context_name.unwrap_or_default(),
        context_enabled: input.context_enabled,
        fs_write: input.fs_write,
        exec_allowed: input.exec_allowed,
    };
    let (grant, token) = crate::remote_mcp::grant_create(db.inner(), &input)?;
    serde_json::to_value(serde_json::json!({ "grant": grant, "token": token }))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn remote_grant_revoke(db: DbState<'_>, id: String) -> Result<(), String> {
    crate::remote_mcp::grant_revoke(db.inner(), &id)
}

#[tauri::command]
pub async fn remote_grant_delete(db: DbState<'_>, id: String) -> Result<(), String> {
    crate::remote_mcp::grant_delete(db.inner(), &id)
}

/// 重新签发授权凭据（旧凭据立即失效）。保留给「手动重置单个授权凭据」场景；
/// 常规轮换已改为：服务启动时全部刷新 / 暂停→继续开放时刷新。
#[tauri::command]
pub async fn remote_grant_rotate_token(db: DbState<'_>, id: String) -> Result<serde_json::Value, String> {
    let token = crate::remote_mcp::grant_rotate_token(db.inner(), &id)?;
    Ok(serde_json::json!({ "token": token }))
}

/// 取授权当前有效凭据（不轮换）。供「复制提示词」随时取用。
#[tauri::command]
pub async fn remote_grant_token(db: DbState<'_>, id: String) -> Result<serde_json::Value, String> {
    let token = crate::remote_mcp::grant_token_get(db.inner(), &id)?;
    Ok(serde_json::json!({ "token": token }))
}

/// 暂停开放：暂停期间该授权的连接一律 403。
#[tauri::command]
pub async fn remote_grant_pause(db: DbState<'_>, id: String) -> Result<(), String> {
    crate::remote_mcp::grant_pause(db.inner(), &id)
}

/// 继续开放：清除暂停标记并刷新凭据。
#[tauri::command]
pub async fn remote_grant_resume(db: DbState<'_>, id: String) -> Result<(), String> {
    crate::remote_mcp::grant_resume(db.inner(), &id)
}

/// 查询尚未处理、尚未过期的 OAuth 授权请求（页面切换/错过事件后可恢复）。
#[tauri::command]
pub async fn remote_oauth_pending_list(
    oauth: tauri::State<'_, std::sync::Arc<crate::remote_oauth::OAuthState>>,
) -> Result<Vec<crate::remote_oauth::PendingConsent>, String> {
    Ok(crate::remote_oauth::pending_list(oauth.inner()))
}

/// 批准时绑定当前开放列表而不是新建单项目授权；拒绝不需开放目录。
#[tauri::command]
pub async fn remote_oauth_decide(
    db: DbState<'_>,
    oauth: tauri::State<'_, std::sync::Arc<crate::remote_oauth::OAuthState>>,
    txn_id: String,
    approve: bool,
) -> Result<(), String> {
    crate::remote_oauth::oauth_decide(db.inner(), oauth.inner(), &txn_id, approve)
}

/// 已签发的 OAuth 令牌列表（设置页展示与吊销）。
#[tauri::command]
pub async fn remote_oauth_tokens_list(db: DbState<'_>) -> Result<serde_json::Value, String> {
    let rows = crate::remote_oauth::tokens_list(db.inner())?;
    serde_json::to_value(rows).map_err(|e| e.to_string())
}

/// 吊销 OAuth 令牌（客户端的 access/refresh 立即失效）。
#[tauri::command]
pub async fn remote_oauth_token_revoke(db: DbState<'_>, id: String) -> Result<(), String> {
    crate::remote_oauth::token_revoke(db.inner(), &id)
}

/// 设置外部编程服务的定时停止（hours<=0 取消；同时持久化配置，下次启动沿用）。
#[tauri::command]
pub async fn remote_timer_set(app: tauri::AppHandle, db: DbState<'_>, hours: f64) -> Result<(), String> {
    if !hours.is_finite() {
        return Err("小时数无效".into());
    }
    if hours <= 0.0 {
        db.set_setting("remote.auto_stop_hours", "0")?;
        crate::remote_mcp::RemoteManager::arm_timer(&app, 0.0);
        return Ok(());
    }
    let h = hours.clamp(0.05, 24.0 * 7.0);
    db.set_setting("remote.auto_stop_hours", &format!("{h}"))?;
    crate::remote_mcp::RemoteManager::arm_timer(&app, h);
    Ok(())
}

/// 回合结束后的执行后动作：sound（系统提示音）/ shutdown（30 秒缓冲，shutdown /a 可取消）/ command。
#[tauri::command]
pub async fn system_after_action(kind: String, command: String) -> Result<(), String> {
    match kind.as_str() {
        "sound" => {
            crate::toast::play_chime();
            Ok(())
        }
        "shutdown" => {
            #[cfg(windows)]
            {
                let mut c = std::process::Command::new("shutdown");
                c.args(["/s", "/t", "30"]);
                crate::setup::hide_console(&mut c);
                c.spawn().map_err(|e| format!("关机计划失败: {e}"))?;
            }
            #[cfg(not(windows))]
            {
                let _ = std::process::Command::new("shutdown").arg("-h").spawn();
            }
            Ok(())
        }
        "command" => {
            let cmd = command.trim().to_string();
            if cmd.is_empty() {
                return Err("命令为空".into());
            }
            tauri::async_runtime::spawn_blocking(move || {
                let mut c = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    c.raw_arg("/C").raw_arg(&cmd);
                    c.creation_flags(0x0800_0000);
                }
                #[cfg(not(windows))]
                {
                    c.arg("-c").arg(&cmd);
                }
                c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                crate::setup::hide_console(&mut c);
                c.spawn().map_err(|e| format!("命令启动失败: {e}"))?;
                Ok::<(), String>(())
            })
            .await
            .map_err(|e| format!("任务失败: {e}"))?
        }
        _ => Err(format!("未知动作 {kind}")),
    }
}

/// 检测 cloudflared 环境：解析路径 + 读取版本（供设置页展示）。
#[tauri::command]
pub async fn remote_cloudflared_status(db: DbState<'_>) -> Result<crate::remote_mcp::CloudflaredStatus, String> {
    Ok(crate::remote_mcp::cloudflared_status(db.inner()))
}

/// 保存手动指定的 cloudflared 路径（空串=清除）。
#[tauri::command]
pub async fn remote_cloudflared_set_path(db: DbState<'_>, path: String) -> Result<(), String> {
    crate::remote_mcp::cloudflared_set_path(db.inner(), &path)
}

/// 下载 cloudflared（可选出站代理，仅作用于本次下载）。隧道运行中拒绝（Windows 下
/// 正在运行的 exe 无法被覆盖，先装会失败到一半）。
#[tauri::command]
pub async fn remote_cloudflared_install(remote: RemoteState<'_>, db: DbState<'_>) -> Result<String, String> {
    {
        let st = remote.status(db.inner());
        if st.tunnel_running {
            return Err("隧道正在运行：请先停止服务再更新 cloudflared".into());
        }
    }
    let proxy = db
        .get_setting("network.proxy")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    tauri::async_runtime::spawn_blocking(move || {
        let appdata = std::env::var("APPDATA").map_err(|_| "无法确定用户数据目录".to_string())?;
        let dir = std::path::PathBuf::from(&appdata)
            .join("com.shidrive.desktop")
            .join("tools")
            .join("cloudflared");
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建目录失败: {e}"))?;
        let dest = dir.join("cloudflared.exe");
        let url = "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe";
        let mut builder = ureq::AgentBuilder::new();
        if let Some(p) = proxy.as_deref().filter(|p| !p.is_empty()) {
            match ureq::Proxy::new(p) {
                Ok(px) => builder = builder.proxy(px),
                Err(e) => return Err(format!("代理配置无效: {e}")),
            }
        }
        let agent = builder.build();
        let resp = agent
            .get(url)
            .call()
            .map_err(|e| format!("下载失败（可配置代理后重试）: {e}"))?;
        let mut reader = resp.into_reader();
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 65536];
        loop {
            let n = reader.read(&mut chunk).map_err(|e| format!("下载中断: {e}"))?;
            if n == 0 { break; }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > 256 * 1024 * 1024 { return Err("下载超过 256MB 上限".into()); }
        }
        let tmp = dest.with_extension("download");
        {
            let mut f = std::fs::File::create(&tmp).map_err(|e| format!("写入失败: {e}"))?;
            std::io::Write::write_all(&mut f, &buf).map_err(|e| format!("写入失败: {e}"))?;
        }
        std::fs::rename(&tmp, &dest).map_err(|e| format!("安装失败: {e}"))?;
        Ok(format!("cloudflared 已安装：{}", dest.display()))
    })
    .await
    .map_err(|e| format!("任务失败: {e}"))?
}

/// 写文本到系统剪贴板。
#[tauri::command]
pub async fn clipboard_write_text(text: String) -> Result<(), String> {
    crate::fsops::copy_text_to_clipboard(&text)
}

/// 读系统剪贴板文本。
#[tauri::command]
pub async fn clipboard_read_text() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(crate::fsops::read_text_from_clipboard)
        .await
        .map_err(|e| format!("读取剪贴板失败: {e}"))?
}

/// 读系统剪贴板图片（截图 / 复制的图片文件），返回 [(mime, base64)]。
#[tauri::command]
pub async fn clipboard_read_images() -> Result<Vec<(String, String)>, String> {
    tauri::async_runtime::spawn_blocking(crate::fsops::read_images_from_clipboard)
        .await
        .map_err(|e| format!("读取剪贴板图片失败: {e}"))?
}

/// 导出项目/上下文/条目/工作流到桌面 JSON 备份，返回文件路径。
#[tauri::command]
pub async fn data_export(db: DbState<'_>) -> Result<String, String> {
    let data = db.export_backup()?;
    let desktop = crate::fsops::desktop_dir()?;
    let path = std::path::PathBuf::from(desktop)
        .join(format!("shidrive-backup-{}.json", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let json = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("写入失败: {e}"))?;
    Ok(path.to_string_lossy().to_string())
}

/// 从备份 JSON 导入（INSERT OR REPLACE，按 id 覆盖），返回写入摘要。
#[tauri::command]
pub async fn data_import(db: DbState<'_>, path: String) -> Result<String, String> {
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("读取失败: {e}"))?;
    let data: serde_json::Value = serde_json::from_str(&raw).map_err(|e| format!("解析失败: {e}"))?;
    if data.get("app").and_then(|v| v.as_str()) != Some("shidrive") {
        return Err("不是使驾的备份文件（缺少 app 标识）".into());
    }
    let counts = db.import_backup(&data)?;
    let summary = counts
        .iter()
        .map(|(t, n)| format!("{t}×{n}"))
        .collect::<Vec<_>>()
        .join("，");
    Ok(format!("导入完成：{summary}"))
}

/// 全局搜索（Alt+F）：文件名快速打开 / 内容搜索。阻塞遍历放到线程池，新请求自动取消旧请求；
/// 内容搜索提供 searchId 时通过 `search://chunk` 边查边实时推给前端。
#[tauri::command]
pub async fn fs_search(app: tauri::AppHandle, opts: crate::search::SearchOpts) -> Result<crate::search::SearchResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::search::search_with_progress(opts, |chunk| {
            let _ = tauri::Emitter::emit(&app, "search://chunk", chunk);
        })
    })
    .await
    .map_err(|e| format!("搜索线程异常: {e}"))?
}

#[tauri::command]
pub async fn fs_search_cancel() -> Result<(), String> {
    crate::search::cancel();
    Ok(())
}

/// 文件树自动刷新：批量取目录签名（子项名+类型的哈希），前端只重载变化的目录。
#[tauri::command]
pub async fn fs_dir_sigs(paths: Vec<String>) -> Result<Vec<Option<String>>, String> {
    tauri::async_runtime::spawn_blocking(move || crate::search::dir_signatures(&paths))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn global_log_list() -> Result<Vec<crate::glog::LogEntry>, String> {
    Ok(crate::glog::list())
}

#[tauri::command]
pub async fn global_log_clear() -> Result<(), String> {
    crate::glog::clear();
    Ok(())
}

/// 前端写全局日志（定时发送等前端功能）。
#[tauri::command]
pub async fn global_log_push(level: String, category: String, message: String) -> Result<(), String> {
    crate::glog::push(&level, &category, message);
    Ok(())
}

/// 聊天回合结束后的「弹窗提醒」：text 为「标题:内容」。立即返回；用户点击通知后
/// 唤出主窗口并发 `notify://clicked`，前端据此切到对应项目/上下文/Agent 会话。
#[tauri::command]
pub async fn system_notify(app: tauri::AppHandle, text: String, context_id: String, agent_type: String) -> Result<(), String> {
    let (title, body) = crate::notify::split_title(&text);
    crate::toast::show(
        &app,
        crate::toast::Toast {
            title,
            body,
            click: crate::toast::ToastClick::Session { context_id, agent_type },
            sound: false,
            timeout_secs: 12,
        },
    )
}

/// 前端气泡提示落日志文件（error/warn 记录详情，便于远程排查）。
#[tauri::command]
pub async fn ui_log(kind: String, text: String) -> Result<(), String> {
    match kind.as_str() {
        "error" => log::error!("[ui] {text}"),
        "warn" => log::warn!("[ui] {text}"),
        _ => log::info!("[ui] {text}"),
    }
    Ok(())
}

/// 在 VS Code 中打开目录（路径可在设置 → 环境与路径指定，留空自动检测）。
#[tauri::command]
pub async fn fs_open_vscode(agents: AgentsState<'_>, path: String) -> Result<(), String> {
    let tools = agents.tools.clone();
    let code = tauri::async_runtime::spawn_blocking(move || tools.vscode_exe())
        .await
        .map_err(|e| format!("查找 VS Code 失败: {e}"))?
        .ok_or_else(|| "未找到 VS Code：请在「设置 → 环境与路径」填写 code 路径".to_string())?;
    fsops::open_in_vscode(&code.to_string_lossy(), &path)
}

/// 卸载 npm 适配器（托管目录与 .tools/acp 中所有安装位置）。
#[tauri::command]
pub async fn agents_uninstall(agents: AgentsState<'_>, db: DbState<'_>, id: String) -> Result<String, String> {
    let sp = crate::agents::spec(&id).ok_or_else(|| format!("未知的 Agent：{id}"))?;
    let pkg = sp.npm.as_ref().ok_or_else(|| format!("{} 为二进制发行，无需卸载适配器。", sp.name))?;
    let mut pkg = pkg.clone();
    agents.disconnect(&id).await;
    if id == "deepseek" {
        let mode = crate::agents::deepseek_source(&Default::default(), crate::agents::deepseek_mode_setting(&db).as_deref()).mode;
        pkg = crate::agents::deepseek_mode_package(&mode)
            .ok_or("当前 DeepSeek 方式为本地 dsh.cmd，无需卸载")?
            .to_owned();
    }
    let proxy = db
        .get_setting("network.proxy")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tools = agents.tools.clone();
    let pkg2 = pkg.clone();
    let out = tauri::async_runtime::spawn_blocking(move || crate::agents::uninstall_adapter(&tools, &pkg2, proxy.as_deref()))
        .await
        .map_err(|e| format!("卸载任务失败: {e}"))??;
    let _ = db.set_setting(&format!("caps.{id}"), "");
    {
        use tauri::Emitter as _;
        let _ = agents.app.emit("acp://caps-invalidated", serde_json::json!({ "agentType": id }));
    }
    Ok(out)
}

/// Node 运行时探测结果（版本 / 来源 / 是否满足 ≥22）。
#[tauri::command]
pub async fn node_status(agents: AgentsState<'_>) -> Result<crate::node_rt::NodeStatus, String> {
    let tools = agents.tools.clone();
    tauri::async_runtime::spawn_blocking(move || Ok(crate::node_rt::node_status(&tools)))
        .await
        .map_err(|e| format!("探测失败: {e}"))?
}

/// 下载 node22 便携版到用户数据目录（仅 Windows；代理只作用于本次下载）。
#[tauri::command]
pub async fn node_download(db: DbState<'_>) -> Result<String, String> {
    let proxy = db
        .get_setting("network.proxy")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    tauri::async_runtime::spawn_blocking(move || crate::node_rt::download_node22(proxy.as_deref()))
        .await
        .map_err(|e| format!("下载任务失败: {e}"))?
}

#[tauri::command]
pub async fn agent_config_get(agents: AgentsState<'_>, agent_type: String) -> Result<AgentLaunch, String> {
    Ok(agents.override_for(&agent_type).await)
}

#[tauri::command]
pub async fn agent_config_set(agents: AgentsState<'_>, agent_type: String, launch: Option<AgentLaunch>) -> Result<(), String> {
    if crate::agents::spec(&agent_type).is_none() {
        return Err(format!("未知的 Agent 类型：{agent_type}"));
    }
    agents.set_override(&agent_type, launch).await;
    Ok(())
}

// ---------- 网站接入 ----------

type WebState<'a> = State<'a, crate::web::WebManager>;

#[tauri::command]
pub async fn web_status(app: tauri::AppHandle, web: WebState<'_>, db: DbState<'_>) -> Result<crate::web::WebStatus, String> {
    Ok(web.status(&app, &db))
}

/// 打开开关并启动服务（访客码未设置时报错，开关保持关闭）
#[tauri::command]
pub async fn web_start(app: tauri::AppHandle, web: WebState<'_>, db: DbState<'_>) -> Result<crate::web::WebStatus, String> {
    web.start(&app, db.inner())?;
    web.set_enabled(&db, true)?;
    Ok(web.status(&app, &db))
}

#[tauri::command]
pub async fn web_stop(app: tauri::AppHandle, web: WebState<'_>, db: DbState<'_>) -> Result<crate::web::WebStatus, String> {
    web.set_enabled(&db, false)?;
    web.stop();
    Ok(web.status(&app, &db))
}

#[tauri::command]
pub async fn web_config_set(
    app: tauri::AppHandle,
    web: WebState<'_>,
    db: DbState<'_>,
    port: Option<u16>,
    public_url: Option<String>,
    guest_code: Option<String>,
    lan: Option<bool>,
) -> Result<crate::web::WebStatus, String> {
    web.configure(&app, db.inner(), port, public_url, guest_code, lan)?;
    Ok(web.status(&app, &db))
}

#[tauri::command]
pub async fn web_revoke_all(web: WebState<'_>) -> Result<usize, String> {
    Ok(web.revoke_all())
}

#[tauri::command]
pub async fn web_generate_code() -> Result<String, String> {
    Ok(crate::web::generate_guest_code())
}

// ---------- 内置 ShiDrive Agent 接口配置 ----------

/// 读取配置：不回显 API Key，只给出 api_key_set 标记。
#[tauri::command]
pub async fn shidrive_agent_config_get(db: DbState<'_>) -> Result<Value, String> {
    let c = crate::agents::shidrive_agent_config(&db);
    Ok(serde_json::json!({
        "base_url": c.base_url, "model": c.model, "models": c.models,
        "max_steps": c.max_steps, "temperature": c.temperature,
        "desktop_tools": c.desktop_tools, "vision": c.vision.unwrap_or(true),
        "ask_mode": c.ask_mode.unwrap_or(false),
        "api_key_set": !c.api_key.trim().is_empty(), "configured": c.configured(),
    }))
}

/// 保存配置。api_key：None = 保留已保存的；"" = 清除。保存后断开现有连接，下次使用按新配置启动。
#[tauri::command]
pub async fn shidrive_agent_config_set(
    agents: AgentsState<'_>, db: DbState<'_>,
    config: crate::agents::ShidriveAgentConfig, api_key: Option<String>,
) -> Result<(), String> {
    let old = crate::agents::shidrive_agent_config(&db);
    let mut c = config;
    c.base_url = c.base_url.trim().trim_end_matches('/').to_string();
    c.model = c.model.trim().to_string();
    c.models = crate::acp_agent::split_models(&c.models).join(", ");
    if !c.base_url.is_empty() { crate::acp_agent::chat_url(&c.base_url)?; }
    if let Some(t) = c.temperature { if !(0.0..=2.0).contains(&t) { return Err("温度需在 0 ~ 2 之间".into()); } }
    c.api_key = match api_key { Some(k) => k.trim().to_string(), None => old.api_key };
    crate::agents::set_shidrive_agent_config(&db, &c)?;
    let _ = db.set_setting("caps.shidrive", "");
    {
        use tauri::Emitter as _;
        let _ = agents.app.emit("acp://caps-invalidated", serde_json::json!({ "agentType": "shidrive" }));
    }
    agents.disconnect("shidrive").await;
    Ok(())
}

/// 获取模型列表 / 测试连接：GET {base}/models；api_key 留空时用已保存的。
#[tauri::command]
pub async fn shidrive_agent_models(db: DbState<'_>, base_url: String, api_key: Option<String>) -> Result<Vec<String>, String> {
    let saved = crate::agents::shidrive_agent_config(&db);
    let key = api_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).unwrap_or(saved.api_key);
    let url = crate::acp_agent::models_url(&base_url)?;
    tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(15))
            .timeout_read(std::time::Duration::from_secs(30))
            .build();
        let mut req = agent.get(&url);
        if !key.is_empty() { req = req.set("Authorization", &format!("Bearer {key}")); }
        let resp = req.call().map_err(|e| match e {
            ureq::Error::Status(code, r) => format!("接口返回 HTTP {code}：{}", r.into_string().unwrap_or_default().chars().take(300).collect::<String>()),
            other => format!("连接失败：{other}"),
        })?;
        let v: Value = serde_json::from_reader(resp.into_reader()).map_err(|e| format!("模型列表无法解析：{e}"))?;
        let mut ids: Vec<String> = v.get("data").and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string)).collect())
            .unwrap_or_default();
        ids.sort();
        Ok(ids)
    }).await.map_err(|e| e.to_string())?
}
