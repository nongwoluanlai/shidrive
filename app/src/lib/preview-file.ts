import { api } from "./ipc";
import { localLinkLine, localLinkPath } from "./markdown";
import { app, currentProject, openEditor, toast } from "./state.svelte";

const RASTER_IMG_RE = /\.(png|jpe?g|gif|webp|bmp|ico|avif)$/i;

const PREVIEW_EXTS = new Set([
  // 图片 & SVG
  "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "avif", "svg",
  // Markdown & 文档
  "md", "markdown", "mdx", "txt", "log", "rst", "adoc", "org", "tex", "csv", "tsv", "diff", "patch",
  // 前端 / Web
  "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "svelte", "vue", "astro",
  "html", "htm", "css", "scss", "sass", "less", "xml", "xsl", "plist",
  // 后端 / 系统 / 脚本
  "rs", "py", "pyw", "pyi", "go", "java", "kt", "kts", "c", "h", "cc", "cpp", "cxx", "hpp",
  "cs", "rb", "php", "swift", "dart", "scala", "lua", "r", "zig", "nim", "ex", "exs", "erl",
  "sh", "bash", "zsh", "fish", "ps1", "psm1", "psd1", "bat", "cmd",
  // 配置 / 数据 / 工程文件
  "json", "jsonc", "json5", "jsonl", "yaml", "yml", "toml", "ini", "cfg", "conf",
  "env", "properties", "sql", "graphql", "gql", "proto", "prisma", "tf", "hcl",
  "cmake", "gradle", "lock", "dockerfile", "makefile",
]);

const PREVIEW_BASENAMES = new Set([
  "dockerfile", "makefile", "license", "readme", "changelog",
  ".gitignore", ".gitattributes", ".editorconfig", ".npmrc", ".dockerignore", ".env",
]);

export function isPreviewableFilePath(path: string): boolean {
  const clean = path.trim().replace(/[\\/]+$/, "");
  if (!clean) return false;
  const base = (clean.split(/[\\/]/).pop() ?? "").toLowerCase();
  if (!base) return false;
  if (PREVIEW_BASENAMES.has(base) || base.startsWith(".env.")) return true;
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return false;
  return PREVIEW_EXTS.has(base.slice(dot + 1));
}

export function resolveLocalFilePath(rawPath: string): string {
  const norm = rawPath.replace(/\//g, "\\");
  if (/^(?:[a-z]:\\|\\\\)/i.test(norm)) {
    return norm;
  }
  const root = (currentProject()?.root_path ?? "").replace(/[\\/]+$/, "");
  const parts = root ? root.split("\\") : [];
  for (const seg of norm.replace(/^\\+/, "").split("\\")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (parts.length > 1) parts.pop();
      continue;
    }
    parts.push(seg);
  }
  return parts.join("\\");
}

/**
 * 正文气泡内单击本地文件链接时：若属于使驾支持预览的后缀，则直接在使驾编辑器中打开查看
 * （含代码/文本、Markdown 预览、图片预览与行号定位）；非支持后缀保持静默，右键菜单行为不变。
 */
export function tryOpenChatFileLink(target: Element | null, e: MouseEvent): boolean {
  if (!target || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return false;
  if (window.getSelection()?.toString()) return false;

  const fileEl = target.closest<HTMLElement>("[data-path]");
  const linkEl = target.closest("a[href]");
  const href = linkEl?.getAttribute("href") ?? "";
  const rawPath = fileEl?.dataset.path ?? (href ? localLinkPath(href) : null);
  if (!rawPath) return false;

  const abs = resolveLocalFilePath(rawPath);
  if (!isPreviewableFilePath(abs)) return false;

  e.preventDefault();
  e.stopPropagation();

  const lineStr = fileEl?.dataset.line;
  const line = (lineStr ? Number(lineStr) : null) ?? (href ? localLinkLine(href) : null) ?? localLinkLine(fileEl?.textContent ?? "");

  void (async () => {
    try {
      if (app.editor && app.editor.path.toLowerCase() === abs.toLowerCase()) {
        app.editor.collapsed = false;
        if (line && line > 0 && !app.editor.binary) {
          app.editorJump = { path: app.editor.path, line, col: 0, len: 0, seq: (app.editorJump?.seq ?? 0) + 1 };
        }
        return;
      }
      const [content, binary] = await api.fsRead(abs);
      if (binary && !RASTER_IMG_RE.test(abs)) {
        toast("info", "该文件为二进制格式，暂不支持在使驾中预览");
        return;
      }
      openEditor(abs, content, binary);
      if (line && line > 0 && !binary) {
        app.editorJump = { path: abs, line, col: 0, len: 0, seq: (app.editorJump?.seq ?? 0) + 1 };
      }
    } catch (err) {
      toast("warn", `无法预览文件：${err}`);
    }
  })();
  return true;
}
