//! Integration with `yuaotian/antigravity-proxy` (`antigravity_proxy.dll` + `agy-acp-proxy.exe`).
//!
//! - On Windows, both `antigravity_proxy.dll` and `agy-acp-proxy.exe` (v2.6.22) are embedded
//!   directly in `shidrive.exe` and auto-extracted to `%APPDATA%\com.shidrive.desktop\tools\agy-proxy\`
//!   on first use (online updates via GitHub Releases remain supported and are never overwritten).
//! - For silent/background invocations (`agy acp` and `agy usage --json`), ShiDrive launches via
//!   `shidrive.exe --agy-proxy-exec --hide <dll_path> -- <agy.exe> ...`, creating `agy.exe` with
//!   `CREATE_SUSPENDED | CREATE_NO_WINDOW` and injecting `antigravity_proxy.dll` directly so no
//!   console window ever flashes.
//! - For interactive CMD login (`agy login`), `agy-acp-proxy.exe` is used inside `cmd /K` so the
//!   terminal waits synchronously and shares the console.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::Db;
use crate::models::AgentLaunch;

const GITHUB_RELEASE_API: &str = "https://api.github.com/repos/yuaotian/antigravity-proxy/releases/latest";
const FALLBACK_TAG: &str = "v2.6.22";
const FALLBACK_ASSET: &str = "antigravity-proxy-v2.6.22-cli-lite-win-x64.zip";
const MAX_ZIP_BYTES: usize = 20 * 1024 * 1024;

#[cfg(windows)]
const EMBEDDED_PROXY_DLL: &[u8] = include_bytes!("../resources/agy-proxy/antigravity_proxy.dll");
#[cfg(windows)]
const EMBEDDED_PROXY_EXE: &[u8] = include_bytes!("../resources/agy-proxy/agy-acp-proxy.exe");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgyProxyStatus {
    pub installed: bool,
    pub wrapper_path: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProxy {
    /// "http" or "socks5"
    pub proxy_type: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

/// Managed storage directory: `%APPDATA%\com.shidrive.desktop\tools\agy-proxy`
pub fn managed_dir() -> Option<PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|a| PathBuf::from(a).join("com.shidrive.desktop").join("tools").join("agy-proxy"))
}

/// Ensure the built-in `antigravity_proxy.dll` + `agy-acp-proxy.exe` are extracted to `managed_dir()`.
/// Never overwrites existing files so user-triggered online updates are preserved.
pub fn ensure_embedded_installed() -> Option<PathBuf> {
    let dir = managed_dir()?;
    #[cfg(windows)]
    {
        if std::fs::create_dir_all(&dir).is_err() {
            return None;
        }
        let dll = dir.join("antigravity_proxy.dll");
        let exe = dir.join("agy-acp-proxy.exe");
        let ver = dir.join("version.txt");
        if !dll.is_file() {
            if let Err(e) = std::fs::write(&dll, EMBEDDED_PROXY_DLL) {
                log::warn!("[agy-proxy] extract embedded antigravity_proxy.dll failed: {e}");
            }
        }
        if !exe.is_file() {
            if let Err(e) = std::fs::write(&exe, EMBEDDED_PROXY_EXE) {
                log::warn!("[agy-proxy] extract embedded agy-acp-proxy.exe failed: {e}");
            }
        }
        if !ver.is_file() && dll.is_file() {
            let _ = std::fs::write(&ver, FALLBACK_TAG);
        }
        if dll.is_file() {
            return Some(dir);
        }
    }
    let _ = &dir;
    None
}

/// Check if `dir` contains both `agy-acp-proxy.exe` and its companion proxy DLL.
pub fn wrapper_in(dir: &Path) -> Option<PathBuf> {
    let exe = dir.join("agy-acp-proxy.exe");
    if !exe.is_file() {
        return None;
    }
    let has_dll = dir.join("antigravity_proxy.dll").is_file() || dir.join("version.dll").is_file();
    if has_dll { Some(exe) } else { None }
}

/// Locate proxy DLL inside `dir` (`antigravity_proxy.dll` preferred over `version.dll`).
pub fn dll_in(dir: &Path) -> Option<PathBuf> {
    let primary = dir.join("antigravity_proxy.dll");
    if primary.is_file() {
        return Some(primary);
    }
    let fallback = dir.join("version.dll");
    if fallback.is_file() {
        return Some(fallback);
    }
    None
}

/// Locate an installed `agy-acp-proxy.exe` wrapper (auto-extracting built-in files first).
pub fn find_wrapper(agy_exe: Option<&Path>) -> Option<PathBuf> {
    let _ = ensure_embedded_installed();
    if let Some(dir) = managed_dir() {
        if let Some(w) = wrapper_in(&dir) {
            return Some(w);
        }
    }
    if let Some(parent) = agy_exe.and_then(|p| p.parent()) {
        if let Some(w) = wrapper_in(parent) {
            return Some(w);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let ide = PathBuf::from(&local).join("Programs").join("antigravity");
        if let Some(w) = wrapper_in(&ide) {
            return Some(w);
        }
        let agy_bin = PathBuf::from(&local).join("agy").join("bin");
        if let Some(w) = wrapper_in(&agy_bin) {
            return Some(w);
        }
    }
    None
}

/// Locate the proxy DLL (`antigravity_proxy.dll`) for direct silent injection.
pub fn find_proxy_dll(agy_exe: Option<&Path>) -> Option<PathBuf> {
    let _ = ensure_embedded_installed();
    if let Some(dir) = managed_dir() {
        if let Some(d) = dll_in(&dir) {
            return Some(d);
        }
    }
    if let Some(parent) = agy_exe.and_then(|p| p.parent()) {
        if let Some(d) = dll_in(parent) {
            return Some(d);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let ide = PathBuf::from(&local).join("Programs").join("antigravity");
        if let Some(d) = dll_in(&ide) {
            return Some(d);
        }
    }
    None
}

pub fn status(agy_exe: Option<&Path>) -> AgyProxyStatus {
    match find_wrapper(agy_exe).or_else(|| find_proxy_dll(agy_exe)) {
        Some(w) => {
            let version = w
                .parent()
                .and_then(|d| std::fs::read_to_string(d.join("version.txt")).ok())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            AgyProxyStatus {
                installed: true,
                wrapper_path: w.to_string_lossy().to_string(),
                version,
            }
        }
        None => AgyProxyStatus {
            installed: false,
            wrapper_path: String::new(),
            version: String::new(),
        },
    }
}

/// Resolve the effective proxy URL for Antigravity (`agy acp`, `agy login`, `agy usage`).
pub fn effective_antigravity_proxy(db: &Db, manual: &AgentLaunch) -> Option<String> {
    let per = manual.proxy.trim();
    if per.eq_ignore_ascii_case("direct") || per.eq_ignore_ascii_case("none") {
        return None;
    }
    if !per.is_empty() {
        return Some(per.to_string());
    }
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        if let Some(v) = manual.env.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            return Some(v.to_string());
        }
    }
    db.get_setting("network.proxy")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Parse proxy URL (`http://127.0.0.1:10809`, `socks5://user:pass@127.0.0.1:10808`, `127.0.0.1:7890`).
pub fn parse_proxy_url(raw: &str) -> Result<ParsedProxy, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("代理地址不能为空".into());
    }
    let (proxy_type, rest) = if let Some((scheme, after)) = s.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        let kind = match lower.as_str() {
            "http" | "https" => "http",
            "socks5" | "socks5h" | "socks" => "socks5",
            other => return Err(format!("不支持的代理协议：{other}（支持 http / socks5）")),
        };
        (kind.to_string(), after)
    } else {
        ("http".to_string(), s)
    };
    let authority = rest.split('/').next().unwrap_or("").trim();
    let (auth_part, host_port) = match authority.rsplit_once('@') {
        Some((a, hp)) => (Some(a), hp),
        None => (None, authority),
    };
    let (username, password) = match auth_part {
        Some(a) => match a.split_once(':') {
            Some((u, p)) => (u.to_string(), p.to_string()),
            None => (a.to_string(), String::new()),
        },
        None => (String::new(), String::new()),
    };
    let (host, port_str) = if let Some(after_open) = host_port.strip_prefix('[') {
        let (h, tail) = after_open.split_once(']').ok_or("无效的 IPv6 代理地址")?;
        let p = tail.strip_prefix(':').ok_or("代理地址缺少端口号")?;
        (h.to_string(), p)
    } else {
        let (h, p) = host_port.rsplit_once(':').ok_or("代理地址缺少端口号（例如 http://127.0.0.1:10809）")?;
        (h.to_string(), p)
    };
    if host.trim().is_empty() {
        return Err("代理主机地址不能为空".into());
    }
    let port: u16 = port_str.parse().map_err(|_| format!("代理端口无效：{port_str}"))?;
    if port == 0 {
        return Err("代理端口不能为 0".into());
    }
    Ok(ParsedProxy {
        proxy_type,
        host: host.trim().to_string(),
        port,
        username,
        password,
    })
}

/// Generate `antigravity-proxy` `config.json` with safe defaults:
/// - loopback & RFC1918 private networks ALWAYS direct (`use_default_private: true`) so local ShiDrive MCP & OAuth callback work
/// - `ui.load_notify: "none"` so background ACP/usage calls never show popups
/// - `ipv6_mode: "block"` when proxy host is IPv4, preventing WSA 10060 timeouts over IPv4 proxies
pub fn build_config_json(proxy: &ParsedProxy) -> Value {
    let ipv6_mode = if proxy.host.contains(':') { "proxy" } else { "block" };
    json!({
        "proxy": {
            "host": proxy.host,
            "port": proxy.port,
            "type": proxy.proxy_type,
            "username": proxy.username,
            "password": proxy.password
        },
        "fake_ip": {
            "enabled": true,
            "cidr": "198.18.0.0/15"
        },
        "timeout": {
            "connect": 8000,
            "send": 8000,
            "recv": 8000
        },
        "child_injection": true,
        "child_injection_mode": "filtered",
        "target_processes": [
            "agy.exe",
            "agy_acp_server.exe",
            "localharness_external.exe",
            "language_server.exe",
            "language_server_windows"
        ],
        "traffic_logging": false,
        "ui": {
            "load_notify": "none"
        },
        "proxy_rules": {
            "allowed_ports": [80, 443],
            "dns_mode": "direct",
            "ipv6_mode": ipv6_mode,
            "udp_mode": "auto",
            "udp_fallback": "block",
            "routing": {
                "enabled": true,
                "priority_mode": "order",
                "default_action": "proxy",
                "use_default_private": true,
                "rules": []
            }
        }
    })
}

/// Write `config.json` next to the proxy wrapper/DLL (always updates our managed copy; for external copies,
/// only writes if `config.json` does not already exist so user's IDE config is not clobbered).
pub fn sync_config(proxy_file: &Path, proxy_url: &str) -> Result<(), String> {
    let Some(dir) = proxy_file.parent() else {
        return Err("无效的代理组件路径".into());
    };
    let is_managed = managed_dir().is_some_and(|m| m == dir);
    let cfg_path = dir.join("config.json");
    if !is_managed && cfg_path.is_file() {
        return Ok(());
    }
    let parsed = parse_proxy_url(proxy_url)?;
    let body = serde_json::to_string_pretty(&build_config_json(&parsed)).map_err(|e| e.to_string())?;
    std::fs::write(&cfg_path, body).map_err(|e| format!("写入 agy-proxy config.json 失败: {e}"))
}

/// Wrap `(agy_exe, args)` with `agy-acp-proxy.exe` (for interactive console commands like `agy login`).
/// Returns `(effective_program, effective_args, used_wrapper)`.
pub fn wrap_launch(agy_exe: &Path, args: Vec<String>, proxy_url: Option<&str>) -> (String, Vec<String>, bool) {
    let agy_str = agy_exe.to_string_lossy().to_string();
    let already_wrapper = agy_exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("agy-acp-proxy.exe"));
    if already_wrapper {
        if let Some(p) = proxy_url {
            let _ = sync_config(agy_exe, p);
        }
        return (agy_str, args, true);
    }
    let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return (agy_str, args, false);
    };
    let Some(wrapper) = find_wrapper(Some(agy_exe)) else {
        return (agy_str, args, false);
    };
    if let Err(e) = sync_config(&wrapper, p) {
        log::warn!("[antigravity] sync agy-proxy config failed: {e}");
        return (agy_str, args, false);
    }
    let mut wrapped_args = Vec::with_capacity(args.len() + 1);
    wrapped_args.push(agy_str);
    wrapped_args.extend(args);
    (wrapper.to_string_lossy().to_string(), wrapped_args, true)
}

/// Wrap `(agy_exe, args)` for silent/background execution (`agy acp` and `agy usage --json`) via
/// `shidrive.exe --agy-proxy-exec --hide <dll_path> -- <agy_exe> <args...>`.
///
/// Unlike external `agy-acp-proxy.exe` (a console exe that spawns `agy.exe` without `CREATE_NO_WINDOW`,
/// causing a brief CMD window flash), this uses `shidrive.exe` (GUI subsystem) and passes
/// `CREATE_SUSPENDED | CREATE_NO_WINDOW` directly to `CreateProcessW`.
pub fn wrap_launch_silent(agy_exe: &Path, args: Vec<String>, proxy_url: Option<&str>) -> (String, Vec<String>, bool) {
    #[cfg(windows)]
    {
        let agy_str = agy_exe.to_string_lossy().to_string();
        let already_wrapper = agy_exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("agy-acp-proxy.exe"));
        if already_wrapper {
            if let Some(p) = proxy_url {
                let _ = sync_config(agy_exe, p);
            }
            return (agy_str, args, true);
        }
        let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) else {
            return (agy_str, args, false);
        };
        let Some(dll) = find_proxy_dll(Some(agy_exe)) else {
            return (agy_str, args, false);
        };
        if let Err(e) = sync_config(&dll, p) {
            log::warn!("[antigravity] sync agy-proxy config failed: {e}");
            return (agy_str, args, false);
        }
        if let Ok(self_exe) = std::env::current_exe() {
            let mut out = Vec::with_capacity(args.len() + 5);
            out.push("--agy-proxy-exec".to_string());
            out.push("--hide".to_string());
            out.push(dll.to_string_lossy().to_string());
            out.push("--".to_string());
            out.push(agy_str);
            out.extend(args);
            return (self_exe.to_string_lossy().to_string(), out, true);
        }
        return wrap_launch(agy_exe, args, proxy_url);
    }
    #[cfg(not(windows))]
    {
        wrap_launch(agy_exe, args, proxy_url)
    }
}

/// Quote a single argument according to Windows `CommandLineToArgvW` rules.
pub fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Entrypoint for `shidrive.exe --agy-proxy-exec [--hide] <dll_path> -- <target> [args...]`.
pub fn run_proxy_exec_cli(args: &[String]) -> i32 {
    #[cfg(windows)]
    {
        let mut idx = 0usize;
        let mut hide = false;
        if args.get(idx).map(|s| s.as_str()) == Some("--hide") {
            hide = true;
            idx += 1;
        }
        let Some(dll_path) = args.get(idx) else {
            eprintln!("[agy-proxy-exec] missing dll path");
            return 2;
        };
        idx += 1;
        if args.get(idx).map(|s| s.as_str()) == Some("--") {
            idx += 1;
        }
        let target_argv = &args[idx..];
        if target_argv.is_empty() {
            eprintln!("[agy-proxy-exec] missing target command");
            return 2;
        }
        match win_exec_injected(Path::new(dll_path), target_argv, hide) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("[agy-proxy-exec] {e}");
                1
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        2
    }
}

#[cfg(windows)]
fn win_exec_injected(dll_path: &Path, target_argv: &[String], hide_window: bool) -> Result<i32, String> {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;

    type Handle = isize;
    const INVALID_HANDLE_VALUE: Handle = -1;
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const STARTF_USESHOWWINDOW: u32 = 0x0000_0001;
    const SW_HIDE: u16 = 0;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const MEM_COMMIT_RESERVE: u32 = 0x1000 | 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const STILL_ACTIVE: u32 = 259;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0800;

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: Handle,
        h_std_output: Handle,
        h_std_error: Handle,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: Handle,
        h_thread: Handle,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[repr(C)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> Handle;
        fn SetHandleInformation(h_object: Handle, dw_mask: u32, dw_flags: u32) -> i32;
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const c_void,
            lp_thread_attributes: *const c_void,
            b_inherit_handles: i32,
            dw_creation_flags: u32,
            lp_environment: *const c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> i32;
        fn VirtualAllocEx(
            h_process: Handle,
            lp_address: *mut c_void,
            dw_size: usize,
            fl_allocation_type: u32,
            fl_protect: u32,
        ) -> *mut c_void;
        fn WriteProcessMemory(
            h_process: Handle,
            lp_base_address: *mut c_void,
            lp_buffer: *const c_void,
            n_size: usize,
            lp_number_of_bytes_written: *mut usize,
        ) -> i32;
        fn VirtualFreeEx(h_process: Handle, lp_address: *mut c_void, dw_size: usize, dw_free_type: u32) -> i32;
        fn GetModuleHandleW(lp_module_name: *const u16) -> Handle;
        fn GetProcAddress(h_module: Handle, lp_proc_name: *const u8) -> *const c_void;
        fn CreateRemoteThread(
            h_process: Handle,
            lp_thread_attributes: *const c_void,
            dw_stack_size: usize,
            lp_start_address: *const c_void,
            lp_parameter: *mut c_void,
            dw_creation_flags: u32,
            lp_thread_id: *mut u32,
        ) -> Handle;
        fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: u32) -> u32;
        fn GetExitCodeThread(h_thread: Handle, lp_exit_code: *mut u32) -> i32;
        fn ResumeThread(h_thread: Handle) -> u32;
        fn TerminateProcess(h_process: Handle, u_exit_code: u32) -> i32;
        fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut u32) -> i32;
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> Handle;
        fn SetInformationJobObject(h_job: Handle, info_class: u32, info: *const c_void, info_len: u32) -> i32;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
        fn GetLastError() -> u32;
    }

    fn to_wide_nul(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    unsafe fn prep_std(id: u32) -> Handle {
        let h = GetStdHandle(id);
        if h == INVALID_HANDLE_VALUE || h == 0 {
            return 0;
        }
        let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        h
    }

    if !dll_path.is_file() {
        return Err(format!("代理 DLL 不存在: {}", dll_path.display()));
    }
    let cmd_str = target_argv.iter().map(|a| quote_win_arg(a)).collect::<Vec<_>>().join(" ");
    let mut cmd_wide = to_wide_nul(OsStr::new(&cmd_str));
    let dll_wide = to_wide_nul(dll_path.as_os_str());
    let kernel32_wide = to_wide_nul(OsStr::new("kernel32.dll"));

    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job != 0 {
            let mut info: JobObjectExtendedLimitInformation = std::mem::zeroed();
            info.basic_limit_information.limit_flags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            let _ = SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
        }

        let mut si: StartupInfoW = std::mem::zeroed();
        si.cb = std::mem::size_of::<StartupInfoW>() as u32;
        si.dw_flags = STARTF_USESTDHANDLES | if hide_window { STARTF_USESHOWWINDOW } else { 0 };
        si.w_show_window = if hide_window { SW_HIDE } else { 1 };
        si.h_std_input = prep_std(STD_INPUT_HANDLE);
        si.h_std_output = prep_std(STD_OUTPUT_HANDLE);
        si.h_std_error = prep_std(STD_ERROR_HANDLE);

        let mut pi: ProcessInformation = std::mem::zeroed();
        let flags = CREATE_SUSPENDED | if hide_window { CREATE_NO_WINDOW } else { 0 };
        if CreateProcessW(
            std::ptr::null(),
            cmd_wide.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            flags,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        ) == 0
        {
            let err = GetLastError();
            if job != 0 {
                CloseHandle(job);
            }
            return Err(format!("CreateProcessW 失败 (err={err})"));
        }

        if job != 0 {
            let _ = AssignProcessToJobObject(job, pi.h_process);
        }

        let inject_res: Result<(), String> = (|| {
            let byte_len = dll_wide.len() * std::mem::size_of::<u16>();
            let remote = VirtualAllocEx(pi.h_process, std::ptr::null_mut(), byte_len, MEM_COMMIT_RESERVE, PAGE_READWRITE);
            if remote.is_null() {
                return Err(format!("VirtualAllocEx 失败 (err={})", GetLastError()));
            }
            if WriteProcessMemory(
                pi.h_process,
                remote,
                dll_wide.as_ptr() as *const c_void,
                byte_len,
                std::ptr::null_mut(),
            ) == 0
            {
                let err = GetLastError();
                VirtualFreeEx(pi.h_process, remote, 0, MEM_RELEASE);
                return Err(format!("WriteProcessMemory 失败 (err={err})"));
            }
            let h_k32 = GetModuleHandleW(kernel32_wide.as_ptr());
            if h_k32 == 0 {
                VirtualFreeEx(pi.h_process, remote, 0, MEM_RELEASE);
                return Err(format!("GetModuleHandleW(kernel32) 失败 (err={})", GetLastError()));
            }
            let load_lib = GetProcAddress(h_k32, b"LoadLibraryW\0".as_ptr());
            if load_lib.is_null() {
                VirtualFreeEx(pi.h_process, remote, 0, MEM_RELEASE);
                return Err(format!("GetProcAddress(LoadLibraryW) 失败 (err={})", GetLastError()));
            }
            let h_thread = CreateRemoteThread(
                pi.h_process,
                std::ptr::null(),
                0,
                load_lib,
                remote,
                0,
                std::ptr::null_mut(),
            );
            if h_thread == 0 {
                let err = GetLastError();
                VirtualFreeEx(pi.h_process, remote, 0, MEM_RELEASE);
                return Err(format!("CreateRemoteThread 失败 (err={err})"));
            }
            let wait_rc = WaitForSingleObject(h_thread, 5000);
            let mut exit_code: u32 = 0;
            let ok = wait_rc == WAIT_OBJECT_0
                && GetExitCodeThread(h_thread, &mut exit_code) != 0
                && exit_code != 0
                && exit_code != STILL_ACTIVE;
            CloseHandle(h_thread);
            if wait_rc == WAIT_OBJECT_0 {
                VirtualFreeEx(pi.h_process, remote, 0, MEM_RELEASE);
            }
            if !ok {
                return Err(format!("注入代理 DLL 失败 (wait={wait_rc}, rc={exit_code})"));
            }
            Ok(())
        })();

        if let Err(e) = inject_res {
            TerminateProcess(pi.h_process, 1);
            CloseHandle(pi.h_thread);
            CloseHandle(pi.h_process);
            if job != 0 {
                CloseHandle(job);
            }
            return Err(e);
        }

        ResumeThread(pi.h_thread);
        CloseHandle(pi.h_thread);

        WaitForSingleObject(pi.h_process, INFINITE);
        let mut exit_code: u32 = 1;
        let _ = GetExitCodeProcess(pi.h_process, &mut exit_code);
        CloseHandle(pi.h_process);
        if job != 0 {
            CloseHandle(job);
        }
        Ok(exit_code as i32)
    }
}

fn http_client(proxy_url: Option<&str>, read_secs: u64) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(read_secs));
    if let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(pr) = ureq::Proxy::new(p) {
            b = b.proxy(pr);
        }
    }
    b.build()
}

fn download_bytes(client: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let resp = client
        .get(url)
        .set("User-Agent", "ShiDrive")
        .call()
        .map_err(|e| format!("下载失败 ({url}): {e}"))?;
    let mut buf = Vec::new();
    resp.into_reader()
        .take((MAX_ZIP_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取下载内容失败: {e}"))?;
    if buf.len() > MAX_ZIP_BYTES {
        return Err("下载文件超过大小限制（20 MB）".into());
    }
    Ok(buf)
}

/// Download & update `agy-acp-proxy.exe` + `antigravity_proxy.dll` from `yuaotian/antigravity-proxy`
/// (`cli-lite-win-x64.zip`) into `%APPDATA%\com.shidrive.desktop\tools\agy-proxy`.
pub fn install_wrapper(proxy_url: Option<&str>) -> Result<String, String> {
    let dir = managed_dir().ok_or("无法确定用户数据目录（APPDATA）")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建目录失败: {e}"))?;

    let client = http_client(proxy_url, 120);
    let (tag, asset_url) = match client
        .get(GITHUB_RELEASE_API)
        .set("User-Agent", "ShiDrive")
        .set("Accept", "application/vnd.github.v3+json")
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    {
        Some(rel) => {
            let tag = rel["tag_name"].as_str().unwrap_or(FALLBACK_TAG).to_string();
            let assets = rel["assets"].as_array().cloned().unwrap_or_default();
            let picked = assets
                .iter()
                .find(|a| a["name"].as_str().unwrap_or("").ends_with("-cli-lite-win-x64.zip"))
                .or_else(|| assets.iter().find(|a| a["name"].as_str().unwrap_or("").ends_with("-cli-win-x64.zip")))
                .and_then(|a| a["browser_download_url"].as_str().map(str::to_string));
            match picked {
                Some(u) => (tag, u),
                None => (
                    FALLBACK_TAG.to_string(),
                    format!("https://github.com/yuaotian/antigravity-proxy/releases/download/{FALLBACK_TAG}/{FALLBACK_ASSET}"),
                ),
            }
        }
        None => (
            FALLBACK_TAG.to_string(),
            format!("https://github.com/yuaotian/antigravity-proxy/releases/download/{FALLBACK_TAG}/{FALLBACK_ASSET}"),
        ),
    };

    let zip_bytes = match download_bytes(&client, &asset_url) {
        Ok(b) => b,
        Err(first_err) => {
            let mirror = format!("https://wget.la/{asset_url}");
            download_bytes(&client, &mirror).map_err(|_| first_err)?
        }
    };

    let reader = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(reader).map_err(|e| format!("解压发布包失败: {e}"))?;
    let mut found_exe = false;
    let mut found_dll = false;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/");
        let base = name.rsplit('/').next().unwrap_or("");
        let target_name = if base.eq_ignore_ascii_case("agy-acp-proxy.exe") {
            found_exe = true;
            "agy-acp-proxy.exe"
        } else if base.eq_ignore_ascii_case("antigravity_proxy.dll") {
            found_dll = true;
            "antigravity_proxy.dll"
        } else {
            continue;
        };
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(|e| format!("读取 {target_name} 失败: {e}"))?;
        std::fs::write(dir.join(target_name), &data)
            .map_err(|e| format!("写入 {target_name} 失败（请先停止正在运行的 Antigravity 会话）: {e}"))?;
    }
    if !found_exe || !found_dll {
        return Err("发布包中缺少 agy-acp-proxy.exe 或 antigravity_proxy.dll".into());
    }
    let _ = std::fs::write(dir.join("version.txt"), &tag);
    if let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = sync_config(&dir.join("antigravity_proxy.dll"), p);
    }
    Ok(format!("已更新 Antigravity 代理组件至 {tag}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_socks5_auth_and_bare_proxy_urls() {
        assert_eq!(
            parse_proxy_url("http://127.0.0.1:10809").unwrap(),
            ParsedProxy {
                proxy_type: "http".into(),
                host: "127.0.0.1".into(),
                port: 10809,
                username: String::new(),
                password: String::new(),
            }
        );
        assert_eq!(
            parse_proxy_url("socks5://alice:secret@127.0.0.1:10808/").unwrap(),
            ParsedProxy {
                proxy_type: "socks5".into(),
                host: "127.0.0.1".into(),
                port: 10808,
                username: "alice".into(),
                password: "secret".into(),
            }
        );
        assert_eq!(
            parse_proxy_url("127.0.0.1:7890").unwrap(),
            ParsedProxy {
                proxy_type: "http".into(),
                host: "127.0.0.1".into(),
                port: 7890,
                username: String::new(),
                password: String::new(),
            }
        );
        assert_eq!(parse_proxy_url("http://[::1]:8080").unwrap().host, "::1");
        assert!(parse_proxy_url("").is_err());
        assert!(parse_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(parse_proxy_url("http://127.0.0.1").is_err());
    }

    #[test]
    fn generated_config_keeps_localhost_direct_and_silent() {
        let p = parse_proxy_url("http://127.0.0.1:10809").unwrap();
        let cfg = build_config_json(&p);
        assert_eq!(cfg["proxy"]["type"], "http");
        assert_eq!(cfg["proxy"]["host"], "127.0.0.1");
        assert_eq!(cfg["proxy"]["port"], 10809);
        assert_eq!(cfg["ui"]["load_notify"], "none");
        assert_eq!(cfg["proxy_rules"]["ipv6_mode"], "block");
        assert_eq!(cfg["proxy_rules"]["routing"]["use_default_private"], true);
    }

    #[test]
    fn effective_antigravity_proxy_respects_direct_and_global_fallback() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.set_setting("network.proxy", "http://127.0.0.1:10809").unwrap();
        let base = AgentLaunch {
            command: String::new(),
            args: vec![],
            env: Default::default(),
            proxy: String::new(),
        };
        assert_eq!(effective_antigravity_proxy(&db, &base).as_deref(), Some("http://127.0.0.1:10809"));

        let mut direct = base.clone();
        direct.proxy = "direct".into();
        assert_eq!(effective_antigravity_proxy(&db, &direct), None);

        let mut custom = base.clone();
        custom.proxy = "socks5://127.0.0.1:10808".into();
        assert_eq!(effective_antigravity_proxy(&db, &custom).as_deref(), Some("socks5://127.0.0.1:10808"));
    }

    #[test]
    fn wrapper_in_requires_both_exe_and_dll() {
        let dir = std::env::temp_dir().join(format!("agy-wrap-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agy-acp-proxy.exe"), b"").unwrap();
        assert_eq!(wrapper_in(&dir), None);
        std::fs::write(dir.join("antigravity_proxy.dll"), b"").unwrap();
        assert_eq!(wrapper_in(&dir), Some(dir.join("agy-acp-proxy.exe")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn quotes_windows_cmdline_args_correctly() {
        assert_eq!(quote_win_arg("usage"), "usage");
        assert_eq!(quote_win_arg("--json"), "--json");
        assert_eq!(quote_win_arg(r"C:\Program Files\agy\agy.exe"), r#""C:\Program Files\agy\agy.exe""#);
        assert_eq!(quote_win_arg(r#"a "b" c\"#), r#""a \"b\" c\\""#);
        assert_eq!(quote_win_arg(""), r#""""#);
    }
}
