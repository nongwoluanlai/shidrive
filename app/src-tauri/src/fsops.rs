//! Filesystem operations for the file tree view.

use chrono::TimeZone;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DirEntryInfo {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: String,
}

/// 目录路径归一化：去掉首尾空白与多余的尾部分隔符，但盘符根目录保留为 `X:\`。
/// 裸 `X:` 在 Windows 上表示「该盘的当前工作目录」（对本进程而言通常是 exe 所在目录），
/// 直接拿去 read_dir / current_dir 会列出错误的位置。空串保持为空。
pub fn normalize_dir(p: &str) -> String {
    let s = p.trim();
    if s.is_empty() {
        return String::new();
    }
    #[cfg(windows)]
    let s = s.replace('/', "\\");
    #[cfg(not(windows))]
    let s = s.to_string();
    let t = s.trim_end_matches(['\\', '/']);
    if t.is_empty() {
        // 纯分隔符（如 `\` 或 `/`）：保留一个
        return s[..1].to_string();
    }
    let b = t.as_bytes();
    if b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return format!("{t}\\");
    }
    t.to_string()
}

pub fn list_dir(path: &str) -> Result<Vec<DirEntryInfo>, String> {
    let mut entries = Vec::new();
    let path = &normalize_dir(path);
    let rd = std::fs::read_dir(path).map_err(|e| format!("无法读取目录 {path}: {e}"))?;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name == ".git" {
            continue;
        }
        let meta = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| {
                chrono::Local
                    .timestamp_opt(d.as_secs() as i64, 0)
                    .single()
                    .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        entries.push(DirEntryInfo {
            name,
            path: e.path().to_string_lossy().to_string(),
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            mtime,
        });
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// 目录在前、文件在后（与 VS Code / 资源管理器一致），同类按名称不区分大小写排序。
fn sort_entries(entries: &mut [DirEntryInfo]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

pub fn read_file(path: &str) -> Result<(String, bool), String> {
    let data = std::fs::read(path).map_err(|e| format!("无法读取文件: {e}"))?;
    if data.len() > 5 * 1024 * 1024 {
        return Err("文件超过 5MB，暂不支持预览".into());
    }
    let binary = data.contains(&0);
    if binary {
        return Ok((format!("[二进制文件，{} 字节]", data.len()), true));
    }
    Ok((String::from_utf8_lossy(&data).to_string(), false))
}

pub fn image_mime(path: &str) -> Option<&'static str> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "svg" => Some("image/svg+xml"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// 读取本地图片为 (mime, base64, size_bytes)，限制 20MB。
pub fn read_image(path: &str) -> Result<(String, String, u64), String> {
    let mime = image_mime(path).ok_or_else(|| "不支持的图片格式".to_string())?;
    let meta = std::fs::metadata(path).map_err(|e| format!("无法读取图片: {e}"))?;
    if meta.len() > 20 * 1024 * 1024 {
        return Err("图片超过 20MB，暂不支持预览".into());
    }
    let data = std::fs::read(path).map_err(|e| format!("无法读取图片: {e}"))?;
    Ok((mime.to_string(), base64_encode(&data), data.len() as u64))
}

pub fn write_file(path: &str, content: &str) -> Result<(), String> {
    std::fs::write(path, content).map_err(|e| format!("写入失败: {e}"))
}

pub fn create_file(path: &str) -> Result<(), String> {
    if std::path::Path::new(path).exists() {
        return Err("文件已存在".into());
    }
    std::fs::write(path, "").map_err(|e| format!("创建失败: {e}"))
}

pub fn create_dir(path: &str) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("创建失败: {e}"))
}

pub fn rename_path(from: &str, to: &str) -> Result<(), String> {
    if std::path::Path::new(to).exists() {
        return Err("目标已存在".into());
    }
    std::fs::rename(from, to).map_err(|e| format!("重命名失败: {e}"))
}

/// Move to recycle bin; falls back to permanent delete when unavailable.
pub fn delete_path(path: &str) -> Result<(), String> {
    match trash::delete(path) {
        Ok(_) => Ok(()),
        Err(e) => {
            let p = std::path::Path::new(path);
            let res = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
            res.map_err(|e2| format!("删除失败（回收站: {e}）: {e2}"))
        }
    }
}

pub fn open_in_explorer(path: &str) -> Result<(), String> {
    // 归一化分隔符（Markdown 里的路径常是正斜杠），避免 /select 静默失败
    let normalized = normalize_dir(&path.replace('/', "\\"));
    let p = std::path::Path::new(&normalized);
    if !p.exists() {
        return Err(format!("路径不存在: {normalized}"));
    }
    if p.is_dir() {
        open::that_detached(&normalized).map_err(|e| e.to_string())
    } else {
        // select the file in its folder
        let mut c = std::process::Command::new("explorer");
        hide_window(&mut c)
            .arg(format!("/select,{normalized}"))
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

pub fn open_in_terminal(path: &str) -> Result<(), String> {
    let path = &normalize_dir(path);
    let script = format!("Set-Location -LiteralPath '{}'; Clear-Host", path.replace('\'', "''"));
    let mut c = std::process::Command::new("powershell");
    new_console(&mut c);
    c.args(["-NoExit", "-NoProfile", "-Command", &script])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("打开终端失败: {e}"))
}

/// Open cmd.exe kept open at the given directory.
///
/// 用进程工作目录（current_dir）定位，而不是拼 `cd /d "..."`：Rust 会把参数里的
/// 双引号转义成 `\"`，cmd 不认这种转义，于是报「文件名、目录名或卷标语法不正确」。
pub fn open_in_cmd(path: &str) -> Result<(), String> {
    let dir = normalize_dir(path);
    let p = std::path::Path::new(&dir);
    if !p.is_dir() {
        return Err(format!("目录不存在: {dir}"));
    }
    let mut c = std::process::Command::new("cmd");
    new_console(&mut c);
    c.current_dir(p)
        .args(["/D", "/K"])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("打开 cmd 失败: {e}"))
}

/// 在 VS Code 中打开目录：直接 spawn code 可执行文件（spawn 不等待）。
/// Rust ≥1.77 对 .cmd/.bat 自动经 cmd /c 安全转义（BatBadBut 修复）；
/// 此前手写 `cmd /d /s /c` + 双重引号包裹的形式会被 cmd 误解析成网络路径
/// 而静默失败（spawn 只启动了 cmd 本身，返回 Ok）。
pub fn open_in_vscode(code_path: &str, dir: &str) -> Result<(), String> {
    let dir = normalize_dir(dir);
    let mut c = std::process::Command::new(code_path);
    c.arg(&dir);
    #[cfg(windows)]
    {
        let lower = code_path.to_ascii_lowercase();
        // code.cmd 是批处理，需要隐藏其控制台窗口；Code.exe 本身是 GUI 程序
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
    }
    c.spawn()
        .map(|_| ())
        .map_err(|e| format!("启动 VS Code 失败: {e}"))
}

/// 终端子进程必须拿到独立的新控制台窗口：父进程带控制台时（dev 启动、
/// bat 启动便携版），console 子进程默认依附父控制台，桌面上看不到任何窗口。
#[cfg(windows)]
fn new_console(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0000_0010) // CREATE_NEW_CONSOLE
}

/// 后台执行的控制台程序不弹窗（CREATE_NO_WINDOW）。
#[cfg(windows)]
fn hide_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000)
}
#[cfg(not(windows))]
fn new_console(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd
}

#[cfg(not(windows))]
fn hide_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd
}

/// Copy file(s)/dir(s) to the SYSTEM clipboard (Explorer-compatible paste).
pub fn copy_to_clipboard(paths: &[String]) -> Result<(), String> {
    let list: Vec<String> = paths
        .iter()
        .map(|p| format!("'{}'", p.replace("'", "''")))
        .collect();
    let script = format!("Set-Clipboard -LiteralPath @({})", list.join(","));
    let mut c = std::process::Command::new("powershell");
    let out = hide_window(&mut c)
        .args(["-NoProfile", "-Command", &script])
        .output()
        .map_err(|e| format!("执行失败: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("复制到剪贴板失败: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Paste file(s)/dir(s) from the SYSTEM clipboard into dest_dir (Explorer copy semantics).
pub fn paste_from_clipboard(dest_dir: &str) -> Result<(), String> {
    let script = format!(
        "$d = Get-Clipboard -Format FileDropList; if ($d) {{ Copy-Item -LiteralPath $d.FullName -Destination '{}' -Recurse -Force }} else {{ Write-Error '剪贴板中没有文件' }}",
        normalize_dir(dest_dir).replace("'", "''")
    );
    let mut c = std::process::Command::new("powershell");
    let out = hide_window(&mut c)
        .args(["-NoProfile", "-Command", &script])
        .output()
        .map_err(|e| format!("执行失败: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("粘贴失败: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Open with the system default application (double-click behavior).
pub fn open_default(path: &str) -> Result<(), String> {
    let path = normalize_dir(path);
    open::that(&path).map_err(|e| format!("打开失败: {e}"))
}

/// 写文本到系统剪贴板（PowerShell Set-Clipboard）。
/// 文本经 stdin（UTF-8）传入：放在 -Command 命令行里会受 Windows 32767 字符
/// 命令行上限约束，长消息「复制全文」直接失败。
pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    let cleaned: String = text.chars().filter(|ch| *ch != '\r').collect();
    let mut c = std::process::Command::new("powershell");
    let mut child = hide_window(&mut c)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::InputEncoding=[Text.UTF8Encoding]::new($false); $t=[Console]::In.ReadToEnd(); Set-Clipboard -Value $t",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("执行失败: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(cleaned.as_bytes()).map_err(|e| format!("写入失败: {e}"))?;
    } // drop → EOF
    let out = child.wait_with_output().map_err(|e| format!("执行失败: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("复制失败: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// 读系统剪贴板文本（PowerShell Get-Clipboard）。
pub fn read_text_from_clipboard() -> Result<String, String> {
    let mut c = std::process::Command::new("powershell");
    let out = hide_window(&mut c)
        .args(["-NoProfile", "-Command", "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-Clipboard -Raw"])
        .output()
        .map_err(|e| format!("执行失败: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string())
    } else {
        Err(format!("读取剪贴板失败: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(windows)]
fn clipboard_may_have_image() -> bool {
    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;
    #[link(name = "user32")]
    extern "system" {
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }
    unsafe {
        if IsClipboardFormatAvailable(CF_DIB) != 0
            || IsClipboardFormatAvailable(CF_BITMAP) != 0
            || IsClipboardFormatAvailable(CF_DIBV5) != 0
            || IsClipboardFormatAvailable(CF_HDROP) != 0
        {
            return true;
        }
        let png: [u16; 4] = [b'P' as u16, b'N' as u16, b'G' as u16, 0];
        let fmt = RegisterClipboardFormatW(png.as_ptr());
        fmt != 0 && IsClipboardFormatAvailable(fmt) != 0
    }
}

#[cfg(not(windows))]
fn clipboard_may_have_image() -> bool {
    false
}

/// 读系统剪贴板图片（截图/复制的图片，或资源管理器复制的图片文件），返回 Vec<(mime, base64)>。
/// 剪贴板里没有图片时返回空数组，供前端回退到文本粘贴。
pub fn read_images_from_clipboard() -> Result<Vec<(String, String)>, String> {
    if !clipboard_may_have_image() {
        return Ok(Vec::new());
    }
    let script = concat!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8;",
        "Add-Type -AssemblyName System.Windows.Forms,System.Drawing;",
        "$done = $false;",
        "if ([System.Windows.Forms.Clipboard]::ContainsData('PNG')) {",
        "  $s = [System.Windows.Forms.Clipboard]::GetData('PNG');",
        "  if ($s -is [System.IO.Stream]) {",
        "    $ms = New-Object System.IO.MemoryStream;",
        "    $s.CopyTo($ms);",
        "    $s.Dispose();",
        "    if ($ms.Length -gt 0) {",
        "      Write-Output ('IMG:' + [Convert]::ToBase64String($ms.ToArray()));",
        "      $done = $true;",
        "    }",
        "    $ms.Dispose();",
        "  }",
        "}",
        "if (-not $done -and [System.Windows.Forms.Clipboard]::ContainsImage()) {",
        "  $img = [System.Windows.Forms.Clipboard]::GetImage();",
        "  if ($img) {",
        "    $ms = New-Object System.IO.MemoryStream;",
        "    $img.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png);",
        "    $img.Dispose();",
        "    Write-Output ('IMG:' + [Convert]::ToBase64String($ms.ToArray()));",
        "    $ms.Dispose();",
        "    $done = $true;",
        "  }",
        "}",
        "if (-not $done -and [System.Windows.Forms.Clipboard]::ContainsFileDropList()) {",
        "  foreach ($f in [System.Windows.Forms.Clipboard]::GetFileDropList()) {",
        "    Write-Output ('FILE:' + $f);",
        "  }",
        "}"
    );
    let mut c = std::process::Command::new("powershell");
    let out = hide_window(&mut c)
        .args(["-STA", "-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("读取剪贴板图片失败: {e}"))?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut images = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if let Some(b64) = line.strip_prefix("IMG:") {
            if !b64.is_empty() {
                images.push(("image/png".to_string(), b64.to_string()));
                break;
            }
        } else if let Some(path) = line.strip_prefix("FILE:") {
            if images.len() >= 8 {
                break;
            }
            if let Some(mime) = image_mime(path) {
                if mime != "image/svg+xml" {
                    if let Ok((m, b64, _)) = read_image(path) {
                        images.push((m, b64));
                    }
                }
            }
        }
    }
    Ok(images)
}

/// Current user's Desktop folder path.
pub fn desktop_dir() -> Result<String, String> {
    let mut c = std::process::Command::new("powershell");
    let out = hide_window(&mut c)
        .args(["-NoProfile", "-Command", "[Console]::OutputEncoding=[Text.Encoding]::UTF8; [Environment]::GetFolderPath('Desktop')"])
        .output()
        .map_err(|e| format!("执行失败: {e}"))?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        Err("无法获取桌面路径".into())
    } else {
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool) -> DirEntryInfo {
        DirEntryInfo { name: name.into(), path: name.into(), is_dir, size: 0, mtime: String::new() }
    }

    #[test]
    fn image_mime_and_base64_work() {
        assert_eq!(image_mime("a/b/pic.PNG"), Some("image/png"));
        assert_eq!(image_mime("photo.jpeg"), Some("image/jpeg"));
        assert_eq!(image_mime("logo.svg"), Some("image/svg+xml"));
        assert_eq!(image_mime("notes.md"), None);
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
    }

    #[test]
    fn normalize_dir_keeps_drive_root() {
        assert_eq!(normalize_dir("D:"), "D:\\");
        assert_eq!(normalize_dir("D:\\"), "D:\\");
        assert_eq!(normalize_dir(" d:\\\\ "), "d:\\");
        assert_eq!(normalize_dir(""), "");
        assert_eq!(normalize_dir("D:\\play\\x\\"), "D:\\play\\x");
    }

    #[test]
    fn directories_come_before_files_then_case_insensitive_name() {
        let mut v = vec![
            entry("README.md", false),
            entry("src", true),
            entry("app.ts", false),
            entry("Docs", true),
            entry(".gitignore", false),
            entry("assets", true),
        ];
        sort_entries(&mut v);
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["assets", "Docs", "src", ".gitignore", "app.ts", "README.md"]);
    }

    #[test]
    fn list_dir_puts_real_directories_first() {
        let root = std::env::temp_dir().join(format!("fsops-sort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("zeta")).unwrap();
        std::fs::create_dir_all(root.join("Beta")).unwrap();
        std::fs::write(root.join("alpha.txt"), "a").unwrap();
        std::fs::write(root.join("Main.rs"), "m").unwrap();
        let names: Vec<_> = list_dir(root.to_str().unwrap()).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Beta", "zeta", "alpha.txt", "Main.rs"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
