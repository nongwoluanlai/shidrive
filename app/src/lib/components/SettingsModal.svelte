<script lang="ts">
  import { app, toast, saveTheme } from "../state.svelte";
  import { api } from "../ipc";
  import { ACCENTS } from "../theme";
  import SkinSettings from "./SkinSettings.svelte";
  import AboutSettings from "./AboutSettings.svelte";
  import { isEnabled as autoStartEnabled, enable as autoStartEnable, disable as autoStartDisable } from "@tauri-apps/plugin-autostart";
  import AgentsAdmin from "./AgentsAdmin.svelte";
  import RemoteMcpSettings from "./RemoteMcpSettings.svelte";
  import WebAccessSettings from "./WebAccessSettings.svelte";
  import AssistantSettings from "./AssistantSettings.svelte";
  import { settingsRequest } from "../assistant/store.svelte";
  import { t } from "../i18n";
  import type { AgentEnvStatusItem, NodeStat } from "../types";

  let tab = $state<"agents" | "remote" | "web" | "assistant" | "theme" | "paths" | "about">("agents");
  // 其它地方（如全局助手卡片）请求打开到指定页签
  $effect(() => {
    if (app.settingsOpen && settingsRequest.tab === "assistant") { tab = "assistant"; settingsRequest.tab = ""; }
  });
  let registry = $state<AgentEnvStatusItem[]>([]);

  // --- paths / ports editing state ---
  let mcpPort = $state("");
  let pythonPath = $state("");
  let nodePath = $state("");
  let proxy = $state("");
  let acpProxyEnabled = $state(false);
  let vscodePath = $state("");
  let pathsLoaded = $state(false);
  let nodeStat = $state<NodeStat | null>(null);
  let nodeBusy = $state(false);
  let autoStart = $state(false);
  let contextHint = $state(true);
  let preventSleep = $state(true);

  async function loadNodeStatus() {
    nodeStat = await api.nodeStatus().catch(() => null);
  }

  async function loadAutoStart() {
    autoStart = await autoStartEnabled().catch(() => false);
    contextHint = ((await api.settingsGet("agent.context_hint").catch(() => null)) ?? "1") !== "0";
    preventSleep = ((await api.settingsGet("system.prevent_sleep").catch(() => null)) ?? "1") !== "0";
  }

  async function exportData() {
    try {
      const path = await api.dataExport();
      toast("ok", t("已导出到 {path}", { path }));
    } catch (e) {
      toast("error", String(e));
    }
  }

  async function importData() {
    const path = await import("../dialog.svelte").then((m) => m.promptDialog({ title: t("导入数据"), label: t("备份 JSON 路径"), initial: "" }));
    if (path === null || !path.trim()) return;
    try {
      const msg = await api.dataImport(path.trim());
      const message = msg.startsWith("导入完成：") ? t("导入完成：{summary}", { summary: msg.slice("导入完成：".length) }) : msg;
      toast("ok", t("{message}（部分界面刷新或重启后完全生效）", { message }));
    } catch (e) {
      toast("error", String(e));
    }
  }

  async function toggleContextHint(e: Event) {
    const on = (e.target as HTMLInputElement).checked;
    contextHint = on;
    await api.settingsSet("agent.context_hint", on ? "1" : "0").catch(() => {});
    toast("ok", t(on ? "已开启：聊天时向 Agent 附加项目与共享上下文说明" : "已关闭会话说明附加"));
  }
  async function togglePreventSleep(e: Event) {
    const on = (e.target as HTMLInputElement).checked;
    preventSleep = on;
    await api.settingsSet("system.prevent_sleep", on ? "1" : "0").catch(() => {});
    toast("ok", t(on ? "已开启：会话或任务运行中阻止系统睡眠" : "已关闭：不再阻止系统睡眠"));
  }
  async function toggleEnterSend(e: Event) {
    const on = (e.target as HTMLInputElement).checked;
    app.enterSend = on;
    await api.settingsSet("chat.enter_send", on ? "1" : "0").catch(() => {});
    toast("ok", t(on ? "已切换：Enter 发送，Shift+Enter 换行" : "已切换：Enter 换行，Ctrl+Enter 发送"));
  }

  async function setLocale(l: "zh" | "en") {
    app.locale = l;
    await api.settingsSet("ui.locale", l).catch(() => {});
  }

  async function toggleAutoStart(v: boolean) {
    try {
      if (v) await autoStartEnable();
      else await autoStartDisable();
      autoStart = v;
      toast("ok", t(v ? "已开启开机自动启动" : "已关闭开机自动启动"));
    } catch (e) {
      toast("error", String(e));
    }
  }

  async function downloadNode() {
    nodeBusy = true;
    toast("info", t("正在下载 node22 便携版（Windows x64）…"));
    try {
      const msg = await api.nodeDownload();
      const ready = /^Node (.+) 已就绪（(.*)\)$/.exec(msg);
      toast("ok", ready ? t("Node {version} 已就绪（{path}）", { version: ready[1], path: ready[2] }) : msg);
      await loadNodeStatus();
      if (nodePath.trim()) {
        toast("warn", t("已下载 Node22，但自定义 Node 路径仍会优先使用；请清空自定义路径、保存并重启使驾。"));
      }
    } catch (e) {
      toast("error", String(e));
    } finally {
      nodeBusy = false;
    }
  }

  async function loadRegistry() {
    registry = await api.agentsRegistry().catch(() => []);
  }

  async function loadPathSettings() {
    mcpPort = String((await api.settingsGet("mcp.port").catch(() => null)) ?? "");
    pythonPath = (await api.settingsGet("tools.python").catch(() => null)) ?? "";
    nodePath = (await api.settingsGet("tools.node").catch(() => null)) ?? "";
    proxy = (await api.settingsGet("network.proxy").catch(() => null)) ?? "";
    acpProxyEnabled = (await api.settingsGet("network.acp_proxy_enabled").catch(() => null)) === "1";
    vscodePath = (await api.settingsGet("tools.vscode").catch(() => null)) ?? "";
    // 检测到 VS Code 而设置里没填 → 自动填入（保存后持久化）
    if (!vscodePath.trim()) {
      const det = await api.setupStatus().then((st) => st.vscode_path).catch(() => "");
      if (det) {
        vscodePath = det;
        void api.settingsSet("tools.vscode", det).catch(() => {});
      }
    }
    void loadNodeStatus();
    void loadAutoStart();
    pathsLoaded = true;
  }

  $effect(() => {
    if (app.settingsOpen && !pathsLoaded) void loadPathSettings();
  });

  async function savePaths(clear = false) {
    try {
      const pairs: [string, string][] = clear
        ? [
            ["mcp.port", ""],
            ["tools.python", ""],
            ["tools.node", ""],
            ["network.proxy", ""],
            ["network.acp_proxy_enabled", "0"],
            ["tools.vscode", ""],
          ]
        : [
            ["mcp.port", mcpPort.trim()],
            ["tools.python", pythonPath.trim()],
            ["tools.node", nodePath.trim()],
            ["network.proxy", proxy.trim()],
            ["network.acp_proxy_enabled", acpProxyEnabled ? "1" : "0"],
            ["tools.vscode", vscodePath.trim()],
          ];
      for (const [k, v] of pairs) await api.settingsSet(k, v);
      if (!clear && mcpPort.trim()) app.mcpPort = Number(mcpPort.trim()) || app.mcpPort;
      await loadPathSettings();
      toast("ok", t(clear ? "已清除自定义路径（重启生效）" : "已保存（MCP 端口与解释器重启后完全生效；ACP 代理将在下次连接适配器时生效）"));
    } catch (e) {
      toast("error", String(e));
    }
  }

  async function pickThemePreset(preset: string) {
    app.theme.preset = preset as "dark" | "light";
    await saveTheme();
  }

  async function pickAccent(color: string) {
    app.theme.accent = color;
    await saveTheme();
  }

  async function onRadius(e: Event) {
    app.theme.radius = Number((e.target as HTMLInputElement).value);
    await saveTheme();
  }

  async function onFontSize(e: Event) {
    app.theme.font_size = Number((e.target as HTMLInputElement).value);
    await saveTheme();
  }

  function close() {
    app.settingsOpen = false;
  }
</script>

{#if app.settingsOpen}
  <div class="modal-backdrop">
    <div class="modal settings">
      <header>{t("设置")} <button class="btn ghost sm" onclick={close}>✕</button></header>
      <div class="tabs">
        <button class:active={tab === "agents"} onclick={() => { tab = "agents"; void loadRegistry(); }}>{t("Agent 管理")}</button>
        <button class:active={tab === "remote"} onclick={() => { tab = "remote"; void loadRegistry(); }}>{t("外部编程接入")}</button>
        <button class:active={tab === "web"} onclick={() => (tab = "web")}>{t("网站接入")}</button>
        <button class:active={tab === "assistant"} onclick={() => (tab = "assistant")}>{t("全局助手")}</button>
        <button class:active={tab === "paths"} onclick={() => (tab = "paths")}>{t("环境与路径")}</button>
        <button class:active={tab === "theme"} onclick={() => (tab = "theme")}>{t("外观主题")}</button>
        <button class:active={tab === "about"} onclick={() => (tab = "about")}>{t("帮助与关于")}</button>
      </div>

      <div class="body">
        {#if tab === "theme"}
          <div class="sec">
            <h3>{t("主题模式")}</h3>
            <div class="presets">
              <button class="preset" class:on={app.theme.preset === "dark"} onclick={() => pickThemePreset("dark")}>
                <span class="chip dark-chip"></span>{t("深色")}
              </button>
              <button class="preset" class:on={app.theme.preset === "light"} onclick={() => pickThemePreset("light")}>
                <span class="chip light-chip"></span>{t("浅色")}
              </button>
            </div>
          </div>
          <div class="sec">
            <h3>{t("强调色")}</h3>
            <div class="accents">
              {#each ACCENTS as a (a.value)}
                <button
                  class="accent"
                  class:on={app.theme.accent === a.value}
                  style="background:{a.value}"
                  title={t(a.name)}
                  onclick={() => pickAccent(a.value)}
                >
                  {#if app.theme.accent === a.value}✓{/if}
                </button>
              {/each}
              <input type="color" bind:value={app.theme.accent} onchange={() => saveTheme()} title={t("自定义颜色")} />
            </div>
          </div>
          <div class="sec">
            <h3>{t("圆角 {radius}px", { radius: app.theme.radius })}</h3>
            <input type="range" min="0" max="18" value={app.theme.radius} oninput={onRadius} />
            <h3>{t("字体大小 {size}px", { size: app.theme.font_size })}</h3>
            <input type="range" min="12" max="18" value={app.theme.font_size} oninput={onFontSize} />
          </div>
          <div class="sec">
            <h3>{t("语言 / Language")}</h3>
            <select class="lang-sel" value={app.locale} onchange={(e) => setLocale((e.target as HTMLSelectElement).value as "zh" | "en")}>
              <option value="zh">{t("简体中文")}</option>
              <option value="en">{t("English")}</option>
            </select>
          </div>
          <SkinSettings />
        {:else if tab === "agents"}
          <AgentsAdmin bind:registry loadRegistry={loadRegistry} />
        {:else if tab === "remote"}
          <RemoteMcpSettings />
        {:else if tab === "web"}
          <WebAccessSettings />
        {:else if tab === "assistant"}
          <AssistantSettings />
        {:else if tab === "about"}
          <AboutSettings />
        {:else}
          <div class="sec">
            <h3>{t("通用")}</h3>
            <label class="check"><input type="checkbox" checked={autoStart} onchange={(e) => toggleAutoStart((e.target as HTMLInputElement).checked)} /> {t("开机自动启动使驾（最小化到托盘运行）")}</label>
            <label class="check"><input type="checkbox" checked={app.enterSend} onchange={toggleEnterSend} /> {t("Enter 发送消息（默认关闭：Enter 换行，Ctrl+Enter 发送）")}</label>
            <label class="check"><input type="checkbox" checked={contextHint} onchange={toggleContextHint} /> {t("聊天时向 Agent 附加项目与共享上下文说明（提醒其读取/记录共享上下文、用工作流设定提醒）")}</label>
            <label class="check"><input type="checkbox" checked={preventSleep} onchange={togglePreventSleep} /> {t("会话或任务运行中则阻止睡眠")}</label>
            <div class="rowbtns">
              <button class="btn sm" onclick={exportData}>{t("导出数据（项目/上下文/工作流 → 桌面）")}</button>
              <button class="btn sm" onclick={importData}>{t("导入数据（备份 JSON）")}</button>
            </div>
          </div>
          <div class="sec">
            <h3>{t("服务与解释器（保存后部分需重启使驾生效）")}</h3>
            <div class="field"><label>{t("MCP 服务端口（共享上下文 /skills 与 /mcp）")}</label><input bind:value={mcpPort} placeholder="8345" /></div>
            <div class="field"><label>{t("Python 解释器路径（工作流 python 节点使用，留空自动检测）")}</label><input bind:value={pythonPath} placeholder={t("自动检测")} /></div>
            <div class="field"><label>{t("VS Code 路径（code.cmd / code，目录树「在 VS Code 中打开」使用，留空自动检测）")}</label><input bind:value={vscodePath} placeholder={t("自动检测")} /></div>
          </div>
          <div class="sec">
            <h3>{t("Node 运行时（适配器安装与启动使用，需 ≥ 22）")}</h3>
            <div class="field"><label>{t("Node 路径（node.exe，留空自动检测）")}</label>
              <input bind:value={nodePath} placeholder={nodeStat?.ok ? t("已自动使用 {version}（{source}）", { version: nodeStat.version, source: t(nodeStat.source) }) : t("请指定 Node 路径或点击下载")} />
            </div>
            {#if nodeStat && !nodeStat.ok}
              <p class="note warn">{nodeStat.source === "未找到" ? t("未检测到可用的 Node（≥ 22）") : t("检测到 {version}（{source}），版本过低或不可用", { version: nodeStat.version || t("不可用的 Node"), source: t(nodeStat.source) })}</p>
            {:else if nodeStat && !nodeStat.deepseek_ok}
              <p class="note warn">{t("当前实际使用的 Node {version} 不满足 DeepSeek 要求（Node 22.19+）；请下载内置 Node22，如配置了自定义 Node 则清除并重启。", { version: nodeStat.version })}</p>
            {/if}
            <div class="rowbtns">
              <button class="btn sm" disabled={nodeBusy} onclick={downloadNode}>{t(nodeBusy ? "下载中…" : "下载 node22（Windows x64）")}</button>
            </div>
            <p class="note">{t("下载解压到用户数据目录 {path}，不影响系统 Node 环境；GitHub 较慢可先在下方填写代理。也可自行指定系统安装的 Node ≥ 22 路径。", { path: "tools\\node22" })}</p>
          </div>
          <div class="sec">
            <h3>{t("网络代理")}</h3>
            <div class="field"><label>{t("HTTP 代理（如 http://127.0.0.1:10809）")}</label><input bind:value={proxy} placeholder={t("留空=直连")} /></div>
            <label class="check"><input type="checkbox" bind:checked={acpProxyEnabled} /> {t("同时将代理用于 ACP 会话（Codex / Claude / Antigravity 等，自动排除本机 MCP）")}</label>
            <p class="note">{t("默认仅用于「安装适配器」与 node22 下载；勾选上方选项后，未单独配置代理的 ACP 会话也会继承此代理（自动配置 NO_PROXY 排除 127.0.0.1 / localhost）。也可在「Agent 管理」中为单个 Agent 单独指定代理或设 direct 强制直连。")}</p>
          </div>
          <div class="rowbtns">
            <button class="btn sm primary" onclick={() => savePaths()}>{t("保存路径与端口")}</button>
            <button class="btn sm" onclick={() => savePaths(true)}>{t("清除自定义（恢复自动检测）")}</button>
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  /* 固定尺寸：切 tab 时对话框不跳变（外部接入操作列加宽后 700→820） */
  .modal.settings {
    width: 820px;
    max-width: 92vw;
    height: min(620px, 86vh);
  }
  .tabs {
    display: flex;
    gap: 4px;
    padding: 8px 18px 0;
    border-bottom: 1px solid var(--border-soft);
  }
  .tabs button {
    padding: 8px 14px;
    color: var(--text-dim);
    border-bottom: 2px solid transparent;
  }
  .tabs button.active {
    color: var(--text);
    border-bottom-color: var(--accent);
    font-weight: 600;
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 18px;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
  }
  .sec h3 {
    font-size: 0.9em;
    color: var(--text-dim);
    margin-bottom: 8px;
    margin-top: 10px;
  }
  .sec h3:first-child {
    margin-top: 0;
  }
  .sec .field {
    display: flex;
    flex-direction: column;
    gap: 3px;
    font-size: 0.88em;
    margin-bottom: 8px;
  }
  .sec .field label {
    color: var(--text-dim);
  }
  .lang-sel {
    max-width: 200px;
  }
  .check {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 0.9em;
    color: var(--text-dim);
    cursor: pointer;
  }
  .check input {
    accent-color: var(--accent);
  }
  .note.warn {
    color: var(--danger);
  }
  .note {
    color: var(--text-faint);
    font-size: 0.8em;
    line-height: 1.5;
    user-select: text;
  }
  .presets {
    display: flex;
    gap: 10px;
  }
  .preset {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 18px;
    border: 2px solid var(--border);
    border-radius: var(--radius);
  }
  .preset.on {
    border-color: var(--accent);
  }
  .chip {
    width: 22px;
    height: 22px;
    border-radius: 6px;
    border: 1px solid var(--border);
  }
  .dark-chip {
    background: #141722;
  }
  .light-chip {
    background: #f2f4f9;
  }
  .accents {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .accent {
    width: 30px;
    height: 30px;
    border-radius: 50%;
    color: #fff;
    border: 2px solid transparent;
    display: flex;
    align-items: center;
    justify-content: center;
    font-size: 13px;
  }
  .accent.on {
    border-color: var(--text);
  }
  input[type="color"] {
    width: 30px;
    height: 30px;
    padding: 2px;
    border-radius: 50%;
  }
  input[type="range"] {
    width: 100%;
    accent-color: var(--accent);
  }
  .rowbtns {
    display: flex;
    gap: 8px;
  }
</style>
