#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod acp;
mod acp_agent;
mod acp_dialect;
mod agy_proxy;
mod assistant;
mod voice;
mod agents;
mod coding_mcp;
mod desktop;
mod commands;
mod db;
mod engine;
mod fsops;
mod glog;
mod notify;
mod search;
mod mcp;
mod wf_graph;
mod manager;
mod models;
mod child_job;
mod remote_mcp;
mod remote_oauth;
mod schedule;
mod node_rt;
mod setup;
mod skins;
mod toast;
mod pet;
mod power;
mod web;

use std::sync::Arc;

use tauri::Manager;

/// 日志初始化：--debug 时 info 级别写文件+控制台，否则仅 warn 到控制台。
fn init_logger(debug: bool) {
    use log::{LevelFilter, Log, Metadata, Record};
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::sync::Mutex;

    struct FileLogger {
        file: Option<Mutex<std::fs::File>>,
        stderr: bool,
        level: LevelFilter,
    }
    impl Log for FileLogger {
        fn enabled(&self, m: &Metadata) -> bool {
            m.level() <= self.level
        }
        fn log(&self, r: &Record) {
            if !self.enabled(r.metadata()) {
                return;
            }
            let ts = chrono::Local::now().format("%m-%d %H:%M:%S");
            let line = format!("[{ts} {}] {}: {}", r.level(), r.target(), r.args());
            if let Some(f) = &self.file {
                if let Ok(mut g) = f.lock() {
                    let _ = writeln!(g, "{line}");
                }
            }
            if self.stderr {
                eprintln!("{line}");
            }
        }
        fn flush(&self) {}
    }

    // 文件日志常开（Info 级）：无论是否 --debug 都能排查问题；--debug 额外输出 stderr。
    // 启动时按 5 MiB 轮转一次，避免日志长期无限膨胀。
    let file = std::env::var("APPDATA").ok().and_then(|a| {
        let dir = std::path::PathBuf::from(a).join("com.shidrive.desktop").join("logs");
        let _ = std::fs::create_dir_all(&dir);
        let log_path = dir.join("shidrive.log");
        if std::fs::metadata(&log_path).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false) {
            let bak = dir.join("shidrive.log.1");
            let _ = std::fs::remove_file(&bak);
            let _ = std::fs::rename(&log_path, &bak);
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .ok()
            .map(Mutex::new)
    });
    let _ = log::set_boxed_logger(Box::new(FileLogger {
        file,
        stderr: debug,
        level: LevelFilter::Info,
    }));
    log::set_max_level(LevelFilter::Info);
}

/// 退出前清理：停外部编程服务（含隧道）、断开全部 ACP 适配器（进程树终止）。
/// Job Object 兜底保证任何退出路径（含强杀）最终不残留子进程；这里做的是
/// 优雅路径——服务日志落"已停止"、pending 请求被正确拒绝、数据库正常关闭。
fn graceful_exit(app: &tauri::AppHandle) {
    if let Some(remote) = app.try_state::<crate::remote_mcp::RemoteManager>() {
        remote.stop();
    }
    if let Some(web) = app.try_state::<crate::web::WebManager>() {
        web.stop();
    }
    if let Some(voice) = app.try_state::<Arc<crate::voice::VoiceRuntime>>() {
        voice.stop_server();
    }
    if let Some(mgr) = app.try_state::<std::sync::Arc<crate::manager::AgentManager>>() {
        let conns = mgr.connection_ids();
        if !conns.is_empty() {
            let mgr = mgr.inner().clone();
            let _ = tauri::async_runtime::block_on(async move {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    for id in conns {
                        mgr.disconnect(&id).await;
                    }
                })
                .await;
            });
        }
    }
    if let Some(sleep) = app.try_state::<Arc<crate::power::SleepInhibitor>>() {
        sleep.release_all();
    }
    // 最后显式终结子进程 Job（工作流 shell、隧道残留等；本机实测
    // kill-on-close 标志读回不符，不依赖句柄关闭语义）
    crate::child_job::terminate_all();
    app.exit(0);
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

/// 第二个实例启动时（任务栏图标再点一次、双击 exe、开机自启撞上手动启动）由已运行的
/// 实例调用：把主窗口从托盘 / 最小化 / 其它窗口后面拉到前台。
/// Windows 只允许"当前前台进程"抢焦点，而此刻拥有前台权的是那个即将退出的新实例，
/// 单靠 set_focus 往往只会让任务栏图标闪烁；先临时置顶再取消是可靠的提升方式。
fn raise_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_always_on_top(true);
        let _ = win.set_focus();
        let _ = win.set_always_on_top(false);
    }
}

fn mcp_stdio_bridge(url: &str) -> i32 {
    use std::io::{BufRead, Write};
    if !url.starts_with("http://127.0.0.1:") && !url.starts_with("http://localhost:") {
        eprintln!("--mcp-stdio 需要本机 MCP 地址，例如 http://127.0.0.1:8345/mcp");
        return 2;
    }
    let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(600)).build();
    let mut session: Option<String> = None;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() { continue; }
        let id = serde_json::from_str::<serde_json::Value>(line).ok().and_then(|v| v.get("id").cloned()).filter(|v| !v.is_null());
        let mut req = agent.post(url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json, text/event-stream");
        if let Some(s) = &session { req = req.set("Mcp-Session-Id", s); }
        let body = match req.send_string(line) {
            Ok(resp) => {
                if let Some(s) = resp.header("Mcp-Session-Id") { session = Some(s.to_string()); }
                resp.into_string().unwrap_or_default()
            }
            Err(ureq::Error::Status(_, resp)) => resp.into_string().unwrap_or_default(),
            Err(e) => match &id {
                Some(id) => serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":format!("使驾 MCP 服务不可达：{e}（请确认使驾正在运行）")}}).to_string(),
                None => String::new(),
            },
        };
        let body = body.trim();
        if body.is_empty() || !body.starts_with('{') { continue; }
        if writeln!(out, "{body}").and_then(|_| out.flush()).is_err() { break; }
    }
    0
}

/// WebView2 启动参数（主窗口在 tauri.conf.json 里配置同一串；同一数据目录下所有窗口必须一致）。
/// 保留 Tauri 默认的 disable-features，再允许无手势自动播放：语音唤醒 / 主动关怀时助手能直接出声。
pub const WEBVIEW_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";

fn main() {
    // 独立模式：shidrive.exe --coding-mcp [--port N] [--root DIR] [--token T] [--bind ADDR]
    let argv: Vec<String> = std::env::args().collect();
    // 静默代理注入执行模式：shidrive.exe --agy-proxy-exec [--hide] <dll> -- <exe> [args...]
    // 必须最先检查，避免把 `--` 后面的目标参数误判为 shidrive 自身标志。
    if argv.get(1).map(|s| s.as_str()) == Some("--agy-proxy-exec") {
        std::process::exit(agy_proxy::run_proxy_exec_cli(&argv[2..]));
    }
    if argv.iter().any(|a| a == "--coding-mcp") {
        std::process::exit(coding_mcp::run(&argv));
    }
    // 内置 ACP Agent：shidrive.exe --acp-agent（由 Agent 管理里的「ShiDrive」启动，stdio JSON-RPC）
    if argv.iter().any(|a| a == "--acp-agent") {
        std::process::exit(acp_agent::run());
    }
    // stdio MCP 桥：shidrive.exe --mcp-stdio <http://127.0.0.1:port/mcp?ctx=..>
    // 供只支持 stdio MCP 的 ACP 适配器使用，逐行转发到本机 HTTP MCP 端点。
    if let Some(i) = argv.iter().position(|a| a == "--mcp-stdio") {
        let url = argv.get(i + 1).cloned().unwrap_or_default();
        std::process::exit(mcp_stdio_bridge(&url));
    }
    // --debug：输出调试面板 + 日志写入文件（%APPDATA%\com.shidrive.desktop\logs\shidrive.log）
    let debug_mode = argv.iter().any(|a| a == "--debug" || a == "--debug=true");
    init_logger(debug_mode);
    std::env::set_var("SHIDRIVE_DEBUG", if debug_mode { "1" } else { "0" });

    tauri::Builder::default()
        // 必须是第一个注册的插件：已有实例在运行时，新进程在这里直接退出，
        // 已运行实例收到回调后唤出主窗口（--coding-mcp 独立模式在上面已提前返回，不受影响）
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            log::info!("second instance launched (cwd={cwd}, argv={argv:?}); raising the main window");
            raise_main_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .setup(|app| {
            use tauri::{
                menu::{Menu, MenuItem},
                tray::{TrayIconBuilder, TrayIconEvent},
            };
            if std::env::var("SHIDRIVE_DEBUG").as_deref() == Ok("1") {
                #[cfg(debug_assertions)]
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.open_devtools();
                }
            }
            // 托盘常驻：左键恢复主窗，右键菜单 打开主页面 / 退出
            let open = MenuItem::with_id(app, "open", "打开主页面", true, None::<&str>)?;
            let pet = MenuItem::with_id(app, "pet", "桌宠助手", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &pet, &quit])?;
            // 托盘用独立的 32px 原生渲染图标：默认图标是 128px，被系统缩到
            // 16/20px 会产生锯齿；32px 原生绘制在小尺寸下边缘干净得多
            let tray_icon = tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))
                .ok()
                .or_else(|| app.default_window_icon().cloned());
            let mut tray = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main_window(app),
                    "pet" => { use tauri::Emitter; let _ = app.emit("pet://summon", ()); }
                    "quit" => graceful_exit(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        button_state: tauri::tray::MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = tray_icon {
                tray = tray.icon(icon);
            }
            tray.build(app)?;

            let data_dir = app.path().app_data_dir().expect("no app data dir");
            std::fs::create_dir_all(&data_dir).ok();
            let db_path = data_dir.join("shidrive.db");
            let db = Arc::new(db::Db::open(&db_path).map_err(|e| format!("打开数据库失败: {e}"))?);
            if let Ok(n) = db.reset_running_bindings() { if n > 0 { log::info!("重置 {n} 个上次未正常结束的会话状态"); } }

            crate::glog::init(app.handle().clone());
            crate::glog::info("app", format!("ShiDrive v{} 已启动", env!("CARGO_PKG_VERSION")));

            let handle = app.handle().clone();
            let agents = Arc::new(manager::AgentManager::new(handle, db.clone()));

            let engine = Arc::new(engine::Engine::new(app.handle().clone(), db.clone(), agents.clone()));
            engine.start();

            // MCP server for shared context + skills
            mcp::start(app.handle().clone(), db.clone(), engine.clone());

            let prevent_sleep = db
                .get_setting(power::SETTING_PREVENT_SLEEP)
                .ok()
                .flatten()
                .as_deref()
                != Some("0");
            let sleep = power::SleepInhibitor::new(prevent_sleep);
            power::start_lock_monitor(app.handle().clone());

            app.manage(db);
            app.manage(agents);
            app.manage(engine);
            app.manage(sleep.clone());
            app.manage(Arc::new(crate::assistant::AssistantRuntime::new(data_dir.clone()).with_sleep(sleep)));
            app.manage(Arc::new(crate::voice::VoiceRuntime::new(data_dir.clone())));
            app.manage(crate::remote_mcp::RemoteManager::new());
            app.manage(crate::toast::ToastState::new());
            app.manage(std::sync::Arc::new(crate::remote_oauth::OAuthState::new()));
            // 网站接入：开关为开时随应用自动启动
            app.manage(crate::web::WebManager::new());
            {
                let h = app.handle().clone();
                let db = h.state::<Arc<db::Db>>().inner().clone();
                h.state::<crate::web::WebManager>().autostart(&h, &db);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // 关闭即隐藏到托盘，保持后台运行（MCP / 定时工作流不中断）
            // 仅主窗口：通知弹窗（toast-*）按正常流程销毁
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // 桌宠被 Alt+F4 关掉：只隐藏，并通知主窗口（否则主窗口以为桌宠还开着）
                if window.label() == crate::pet::LABEL {
                    api.prevent_close();
                    crate::pet::hide(window.app_handle());
                    return;
                }
                if window.label() != "main" {
                    return;
                }
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            pet::pet_show,
            pet::pet_hide,
            pet::pet_open_main,
            pet::pet_regions,
            commands::projects_list,
            commands::projects_create,
            commands::projects_update,
            commands::projects_delete,
            commands::contexts_list,
            commands::contexts_create,
            commands::contexts_update,
            commands::contexts_delete,
            commands::context_entries_list,
            commands::context_entry_add,
            commands::context_entry_update,
            commands::context_entry_delete,
            commands::context_commits_list,
            commands::binding_get,
            commands::binding_unbind,
            commands::acp_status,
            commands::acp_connect,
            commands::acp_disconnect,
            commands::acp_session_new,
            commands::acp_deepseek_new,
            commands::acp_pi_login,
            commands::acp_antigravity_proxy_install,
            commands::acp_antigravity_login,
            commands::acp_antigravity_usage,
            commands::deepseek_redetect,
            commands::deepseek_set_source,
            commands::deepseek_resolve_dsh,
            commands::pick_folder,
            commands::acp_prompt,
            commands::acp_cancel,
            commands::acp_steer,
            commands::acp_set_mode,
            commands::acp_set_config_option,
            commands::acp_respond_permission,
            commands::acp_respond_elicitation,
            commands::acp_sessions_list,
            commands::acp_session_bind,
            commands::bindings_all,
            commands::binding_set_title,
            commands::binding_set_model,
            commands::workflow_move,
            commands::contexts_all,
            commands::active_runs,
            commands::fs_list,
            commands::fs_read,
            commands::fs_read_image,
            commands::fs_write,
            commands::fs_create_file,
            commands::fs_create_dir,
            commands::fs_rename,
            commands::fs_delete,
            commands::fs_open_explorer,
            commands::fs_open_terminal,
            commands::fs_open_cmd,
            commands::fs_open_vscode,
            commands::fs_open_default,
            commands::fs_copy_to_clipboard,
            commands::fs_paste_from_clipboard,
            commands::fs_desktop_dir,
            commands::chat_store_get,
            commands::chat_store_set,
            commands::chat_store_delete,
            commands::workflows_list,
            commands::workflow_create,
            commands::workflow_update,
            commands::workflow_delete,
            commands::workflow_run,
            commands::workflow_stop,
            commands::runs_list,
            commands::settings_get,
            assistant::assistant_config_get,
            assistant::assistant_config_set,
            assistant::assistant_send,
            assistant::assistant_greet,
            assistant::assistant_care,
            assistant::assistant_wake,
            assistant::assistant_wake_fail,
            assistant::assistant_cancel,
            assistant::assistant_session_reset,
            assistant::assistant_messages,
            assistant::assistant_messages_clear,
            assistant::assistant_memories,
            assistant::assistant_memory_add,
            assistant::assistant_memory_update,
            assistant::assistant_memory_delete,
            assistant::assistant_memory_summarize,
            assistant::assistant_models,
            voice::voice_config_get,
            voice::voice_config_set,
            voice::voice_status,
            voice::voice_install,
            voice::voice_cancel_install,
            voice::voice_remove,
            voice::voice_pick_pack,
            voice::voice_import_pack,
            voice::voice_open_dir,
            voice::voice_stt,
            voice::voice_tts,
            voice::voice_stop_server,
            voice::voice_kws_feed,
            voice::voice_kws_stop,
            voice::voice_wake_raise,
            commands::settings_set,
            commands::setup_status,
            commands::remote_mcp_start,
            commands::remote_mcp_stop,
            commands::remote_mcp_status,
            commands::remote_grants_list,
            commands::remote_grant_create,
            commands::remote_grant_revoke,
            commands::remote_grant_delete,
            commands::remote_grant_rotate_token,
            commands::remote_grant_token,
            commands::remote_grant_pause,
            commands::remote_grant_resume,
            commands::remote_timer_set,
            commands::system_after_action,
            power::system_is_locked,
            commands::remote_oauth_pending_list,
            commands::remote_oauth_decide,
            commands::remote_oauth_tokens_list,
            commands::remote_oauth_token_revoke,
            commands::remote_cloudflared_install,
            commands::remote_cloudflared_status,
            commands::remote_cloudflared_set_path,
            commands::remote_tunnel_start,
            commands::remote_tunnel_stop,
            commands::skin_import,
            commands::skins_list,
            commands::skin_asset_data,
            commands::skin_asset_read,
            commands::skin_import_bytes,
            commands::skin_delete,
            commands::clipboard_write_text,
            commands::clipboard_read_text,
            commands::clipboard_read_images,
            commands::ui_log,
            commands::fs_search,
            commands::fs_search_cancel,
            commands::fs_dir_sigs,
            commands::global_log_list,
            commands::global_log_clear,
            commands::global_log_push,
            commands::system_notify,
            toast::toast_info,
            toast::toast_action,
            commands::data_export,
            commands::data_import,
            commands::node_status,
            commands::node_download,
            commands::agent_config_get,
            commands::agent_config_set,
            commands::agents_registry,
            commands::shidrive_agent_config_get,
            commands::shidrive_agent_config_set,
            commands::shidrive_agent_models,
            commands::agents_enabled_get,
            commands::agents_enabled_set,
            commands::agents_bootstrap,
            commands::agents_uninstall,
            commands::web_status,
            commands::web_start,
            commands::web_stop,
            commands::web_config_set,
            commands::web_revoke_all,
            commands::web_generate_code,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
