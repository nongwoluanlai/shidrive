<script lang="ts">
  // 沙箱化工作流自定义工具面板宿主：
  // 将 Agent/用户编写的 ui_html 渲染在 sandbox="allow-scripts" 的 iframe 内，
  // 实时注入使驾当前主题/皮肤 CSS 变量与基础组件样式，并通过 window.shidrive 暴露受控联动桥。
  import { onDestroy, onMount } from "svelte";
  import type { Workflow, WorkflowRun } from "../types";
  import { api } from "../ipc";
  import { exportThemeVars } from "../theme";
  import { toast } from "../state.svelte";

  interface Props {
    workflow: Workflow;
    projectRoot: string;
    running: boolean;
    runId: string | null;
    runStatus?: string;
    runs?: WorkflowRun[];
    liveLog: string;
    onRun: (envOverrides?: Record<string, string>) => Promise<boolean>;
    onStop: () => Promise<void>;
    onSetEnv: (patch: Record<string, string>) => void;
  }

  let { workflow, projectRoot, running, runId, runStatus = "idle", runs = [], liveLog, onRun, onStop, onSetEnv }: Props = $props();

  let iframeEl = $state<HTMLIFrameElement | null>(null);
  let lastLog = "";

  function collectStepEnv(w: Workflow): Record<string, string> {
    const merged: Record<string, string> = {};
    for (const st of w.steps) {
      if (st.type === "env" && st.vars) {
        Object.assign(merged, st.vars);
      }
    }
    return merged;
  }

  function themeCssLines(vars: Record<string, string>): string {
    const lines: string[] = [];
    for (const [k, v] of Object.entries(vars)) {
      if (k.startsWith("--") && v) {
        lines.push(`${k}: ${v};`);
      }
    }
    return lines.join("\n");
  }

  function buildSrcdoc(html: string): string {
    const vars = exportThemeVars();
    const preset = vars.preset === "light" ? "light" : "dark";
    const cssTokens = themeCssLines(vars);
    const baseStyle = `
:root {
  color-scheme: ${preset};
  --bg: #0e1017;
  --bg-panel: #141722;
  --bg-elev: #1b1f2e;
  --bg-elev2: #232840;
  --border: #262c40;
  --border-soft: #1f2436;
  --text: #e7eaf3;
  --text-dim: #9ba3b8;
  --text-faint: #69708a;
  --accent: #4da3ff;
  --accent-contrast: #ffffff;
  --accent-soft: rgba(77, 163, 255, 0.14);
  --ok: #4cc38a;
  --warn: #e8a33d;
  --danger: #e5686f;
  --code-bg: #10131d;
  --radius: 10px;
  --font-size: 14px;
  --font: "Segoe UI", "Microsoft YaHei UI", "PingFang SC", system-ui, -apple-system, sans-serif;
  --mono: "Cascadia Code", Consolas, "JetBrains Mono", monospace;
  ${cssTokens}
}
* { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  background: transparent;
  color: var(--text);
  font-family: var(--font);
  font-size: var(--font-size);
  line-height: 1.5;
}
body {
  padding: 16px 18px 24px;
}
h1, h2, h3, h4 { margin: 0 0 8px; font-weight: 600; color: var(--text); }
p { margin: 0 0 8px; }
.dim { color: var(--text-dim); }
.hint { color: var(--text-faint); font-size: 0.85em; }
.mono { font-family: var(--mono); }
.card {
  background: var(--bg-panel);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius);
  padding: 14px 16px;
  margin-bottom: 12px;
}
.row { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
.grid { display: grid; gap: 12px; }
.grid-2 { display: grid; grid-template-columns: repeat(auto-fit, minmax(220px, 1fr)); gap: 12px; }
.field { display: flex; flex-direction: column; gap: 5px; margin-bottom: 10px; min-width: 0; flex: 1; }
.field > label { font-size: 0.86em; color: var(--text-dim); }
input[type="text"], input[type="number"], input[type="password"], input[type="search"], input[type="url"], input[type="date"], input[type="time"], input[type="datetime-local"], input:not([type]), select, textarea {
  width: 100%;
  background: var(--bg-elev);
  color: var(--text);
  border: 1px solid var(--border);
  border-radius: calc(var(--radius) * 0.72);
  padding: 7px 10px;
  font: inherit;
  outline: none;
  transition: border-color 0.15s;
}
input:focus, select:focus, textarea:focus { border-color: var(--accent); }
textarea { resize: vertical; min-height: 70px; }
label.check, label.toggle {
  display: inline-flex; align-items: center; gap: 6px; cursor: pointer; color: var(--text); font-size: 0.92em;
}
.btn {
  display: inline-flex; align-items: center; justify-content: center; gap: 6px;
  padding: 7px 13px;
  border-radius: calc(var(--radius) * 0.72);
  border: 1px solid var(--border);
  background: var(--bg-elev);
  color: var(--text);
  font: inherit;
  font-size: 0.92em;
  cursor: pointer;
  transition: filter 0.15s, border-color 0.15s;
}
.btn:hover:not(:disabled) { border-color: var(--accent); filter: brightness(1.06); }
.btn:disabled { opacity: 0.5; cursor: not-allowed; }
.btn.sm { padding: 4px 10px; font-size: 0.84em; }
.btn.primary { background: var(--accent); border-color: var(--accent); color: var(--accent-contrast); font-weight: 500; }
.btn.danger { background: color-mix(in srgb, var(--danger) 16%, transparent); border-color: color-mix(in srgb, var(--danger) 55%, var(--border)); color: var(--danger); }
.badge {
  display: inline-flex; align-items: center; gap: 4px;
  padding: 2px 8px; border-radius: 999px; font-size: 0.8em;
  background: var(--bg-elev); color: var(--text-dim); border: 1px solid var(--border-soft);
}
.badge.accent { color: var(--accent); border-color: color-mix(in srgb, var(--accent) 45%, var(--border)); background: var(--accent-soft); }
.badge.ok { color: var(--ok); border-color: color-mix(in srgb, var(--ok) 45%, var(--border)); }
.badge.warn { color: var(--warn); border-color: color-mix(in srgb, var(--warn) 45%, var(--border)); }
.badge.danger { color: var(--danger); border-color: color-mix(in srgb, var(--danger) 45%, var(--border)); }
pre, code { font-family: var(--mono); background: var(--code-bg); border-radius: 6px; }
pre { padding: 10px 12px; overflow: auto; border: 1px solid var(--border-soft); margin: 8px 0; font-size: 0.88em; }
::-webkit-scrollbar { width: 8px; height: 8px; }
::-webkit-scrollbar-thumb { background: var(--scroll, var(--border)); border-radius: 4px; }
::-webkit-scrollbar-track { background: transparent; }
`;

    // Note: escape `</script` inside script string just in case
    const bridgeScript = `
(function() {
  var reqId = 0;
  var pending = new Map();
  var logCbs = new Set();
  var statusCbs = new Set();
  var themeCbs = new Set();

  function rpc(action, payload) {
    return new Promise(function(resolve, reject) {
      var id = ++reqId;
      pending.set(id, { resolve: resolve, reject: reject });
      window.parent.postMessage({ __shidrive_wf: true, id: id, action: action, payload: payload }, "*");
    });
  }

  function applyTheme(preset, vars) {
    document.documentElement.dataset.theme = preset === "light" ? "light" : "dark";
    document.documentElement.style.colorScheme = preset === "light" ? "light" : "dark";
    if (vars && typeof vars === "object") {
      Object.keys(vars).forEach(function(k) {
        if (k.indexOf("--") === 0 && typeof vars[k] === "string") {
          document.documentElement.style.setProperty(k, vars[k]);
        }
      });
    }
  }

  window.addEventListener("message", function(ev) {
    var d = ev.data;
    if (!d || !d.__shidrive_host) return;
    if (d.type === "reply" && pending.has(d.id)) {
      var p = pending.get(d.id);
      pending.delete(d.id);
      if (d.error) p.reject(new Error(d.error));
      else p.resolve(d.result);
    } else if (d.type === "theme") {
      applyTheme(d.preset, d.vars);
      themeCbs.forEach(function(cb) { try { cb({ preset: d.preset, vars: d.vars }); } catch (_) {} });
    } else if (d.type === "status") {
      statusCbs.forEach(function(cb) { try { cb(d.payload); } catch (_) {} });
    } else if (d.type === "log") {
      logCbs.forEach(function(cb) { try { cb(d.chunk, d.fullLog, d.runId, !!d.reset); } catch (_) {} });
    }
  });

  window.shidrive = {
    getState: function() { return rpc("getState"); },
    getRuns: function(limit) { return rpc("getRuns", limit || 10); },
    setEnv: function(patch) { return rpc("setEnv", patch || {}); },
    run: function(envOverrides) { return rpc("run", envOverrides || null); },
    stop: function() { return rpc("stop"); },
    pickFolder: function(title) { return rpc("pickFolder", title || ""); },
    copy: function(text) { return rpc("copy", String(text == null ? "" : text)); },
    toast: function(kind, text) { window.parent.postMessage({ __shidrive_wf: true, action: "toast", payload: { kind: kind || "info", text: String(text || "") } }, "*"); },
    onLog: function(cb) { logCbs.add(cb); return function() { logCbs.delete(cb); }; },
    onStatus: function(cb) { statusCbs.add(cb); return function() { statusCbs.delete(cb); }; },
    onTheme: function(cb) { themeCbs.add(cb); return function() { themeCbs.delete(cb); }; }
  };
})();
`;

    // 若作者传入了完整 HTML 文档，剥离外层 <html>/<body> 标签避免嵌套破坏布局
    let bodyHtml = html;
    if (/^\s*<!doctype\b/i.test(bodyHtml) || /<html[\s>]/i.test(bodyHtml)) {
      const m = bodyHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
      const headStyles = [...bodyHtml.matchAll(/<style[^>]*>[\s\S]*?<\/style>/gi)].map((x) => x[0]).join("\n");
      if (m) bodyHtml = `${headStyles}\n${m[1]}`;
    }

    return `<!doctype html>
<html data-theme="${preset}">
<head>
<meta charset="utf-8" />
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data: blob:; font-src data:;" />
<style>${baseStyle}</style>
<script>${bridgeScript}<\/script>
</head>
<body>
${bodyHtml}
</body>
</html>`;
  }

  const srcdoc = $derived(buildSrcdoc(workflow.ui_html ?? ""));

  function postToFrame(msg: Record<string, unknown>) {
    iframeEl?.contentWindow?.postMessage({ __shidrive_host: true, ...msg }, "*");
  }

  function pushTheme() {
    const vars = exportThemeVars();
    postToFrame({ type: "theme", preset: vars.preset === "light" ? "light" : "dark", vars });
  }

  function onFrameLoad() {
    pushTheme();
    const status = running ? "running" : (runStatus || "idle");
    postToFrame({ type: "status", payload: { running, runId, status } });
    if (liveLog) {
      lastLog = liveLog;
      postToFrame({ type: "log", chunk: liveLog, fullLog: liveLog, runId, reset: true });
    } else {
      lastLog = "";
    }
  }

  function currentStatePayload() {
    const vars = exportThemeVars();
    const last = runs[0] ?? null;
    return {
      workflowId: workflow.id,
      workflowName: workflow.name,
      description: workflow.description,
      projectRoot,
      env: { ...(workflow.env ?? {}) },
      stepEnv: collectStepEnv(workflow),
      running,
      runId,
      status: running ? "running" : (runStatus || last?.status || "idle"),
      lastRun: last
        ? { id: last.id, status: last.status, trigger: last.trigger, started_at: last.started_at, finished_at: last.finished_at, log: last.log }
        : null,
      theme: { preset: vars.preset === "light" ? "light" : "dark", vars },
    };
  }

  async function onMessage(ev: MessageEvent) {
    if (!iframeEl || ev.source !== iframeEl.contentWindow) return;
    const d = ev.data;
    if (!d || !d.__shidrive_wf) return;
    const reply = (result?: unknown, error?: string) => {
      if (d.id !== undefined) postToFrame({ type: "reply", id: d.id, result, error });
    };
    try {
      switch (d.action) {
        case "getState":
          reply(currentStatePayload());
          break;
        case "getRuns": {
          const lim = Math.max(1, Math.min(30, Number(d.payload) || 10));
          const list = await api.runsList(workflow.id).catch(() => runs);
          reply(list.slice(0, lim).map((r) => ({
            id: r.id,
            status: r.status,
            trigger: r.trigger,
            started_at: r.started_at,
            finished_at: r.finished_at,
            log: r.log,
          })));
          break;
        }
        case "setEnv": {
          const patch: Record<string, string> = {};
          if (d.payload && typeof d.payload === "object") {
            for (const [k, v] of Object.entries(d.payload as Record<string, unknown>)) {
              if (k) patch[k] = v == null ? "" : String(v);
            }
          }
          onSetEnv(patch);
          reply(true);
          break;
        }
        case "run": {
          let overrides: Record<string, string> | undefined;
          if (d.payload && typeof d.payload === "object") {
            overrides = {};
            for (const [k, v] of Object.entries(d.payload as Record<string, unknown>)) {
              if (k) overrides[k] = v == null ? "" : String(v);
            }
          }
          const ok = await onRun(overrides);
          reply(ok);
          break;
        }
        case "stop":
          await onStop();
          reply(true);
          break;
        case "pickFolder": {
          const dir = await api.pickFolder(typeof d.payload === "string" && d.payload ? d.payload : undefined);
          reply(dir);
          break;
        }
        case "copy": {
          const txt = String(d.payload ?? "");
          // 沙箱 iframe 获焦时 WebView2 的 navigator.clipboard.writeText 容易失败，优先走宿主 Tauri 剪贴板命令
          try {
            await api.clipboardWriteText(txt);
          } catch {
            await navigator.clipboard.writeText(txt);
          }
          reply(true);
          break;
        }
        case "toast": {
          const k = d.payload?.kind;
          const kind = k === "ok" || k === "warn" || k === "error" ? k : "info";
          if (d.payload?.text) toast(kind, String(d.payload.text));
          break;
        }
        default:
          reply(undefined, `unknown action: ${String(d.action)}`);
      }
    } catch (e) {
      reply(undefined, String(e));
    }
  }

  // Push running / terminal status updates
  $effect(() => {
    const status = running ? "running" : (runStatus || "idle");
    const payload = { running, runId, status };
    postToFrame({ type: "status", payload });
  });

  // Push incremental log updates (also notify on log reset for new runs)
  $effect(() => {
    const text = liveLog;
    if (!text) {
      if (lastLog) {
        lastLog = "";
        postToFrame({ type: "log", chunk: "", fullLog: "", runId, reset: true });
      }
      return;
    }
    const reset = !lastLog || !text.startsWith(lastLog);
    const chunk = reset ? text : text.slice(lastLog.length);
    lastLog = text;
    if (chunk || reset) {
      postToFrame({ type: "log", chunk, fullLog: text, runId, reset });
    }
  });

  let mo: MutationObserver | null = null;
  onMount(() => {
    window.addEventListener("message", onMessage);
    mo = new MutationObserver(() => pushTheme());
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["style", "data-theme", "class"] });
    mo.observe(document.body, { attributes: true, attributeFilter: ["style", "data-skin", "class"] });
    return () => {
      window.removeEventListener("message", onMessage);
      mo?.disconnect();
    };
  });

  onDestroy(() => {
    window.removeEventListener("message", onMessage);
    mo?.disconnect();
  });
</script>

<div class="ui-host">
  <iframe
    bind:this={iframeEl}
    class="ui-frame"
    title={workflow.name}
    sandbox="allow-scripts"
    srcdoc={srcdoc}
    onload={onFrameLoad}
  ></iframe>
</div>

<style>
  .ui-host {
    flex: 1;
    min-height: 380px;
    background: var(--bg-panel);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius);
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }
  .ui-frame {
    width: 100%;
    height: 100%;
    flex: 1;
    border: none;
    background: transparent;
  }
</style>
