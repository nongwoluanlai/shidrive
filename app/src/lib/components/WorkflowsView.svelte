<script lang="ts">
  // 图形化工作流：SVG 节点画布（并行分支、自由连线）+ 触发按钮 + {t("运行历史")}右列。
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import { app, currentProject, refreshWorkflows, toast } from "../state.svelte";
  import { api, RUN_HISTORY_LIMIT } from "../ipc";
  import type { Edge, ScheduleConfig, Workflow, WorkflowRun, WorkflowStep } from "../types";
  import { onceFromInput, onceToInput, runWorkflowInteractive, scheduleText } from "./wf-shared";
  import { flushWorkflowSaves, forgetWorkflow, isDirty, trackWorkflowEdit } from "./wf-autosave.svelte";
  import { confirmDialog, promptDialog } from "../dialog.svelte";
  import { firstLineOf } from "./wf-firstline";
  import ContextMenu from "./ContextMenu.svelte";
  import WorkflowUiHost from "./WorkflowUiHost.svelte";
  import { t } from "../i18n";
  import type { MenuItem } from "./menu-item";

  const project = $derived(currentProject());
  const workflows = $derived(app.workflows);
  let contexts = $state<{ id: string; name: string }[]>([]);
  let runs = $state<WorkflowRun[]>([]);
  let openRun = $state<string | null>(null);
  let rlogEl = $state<HTMLPreElement | null>(null);
  let rlogPinned = $state(true);
  let nodeMeasureRev = $state(0);

  async function refreshRuns(wfId: string, preferredRunId?: string | null) {
    try {
      const list = await api.runsList(wfId);
      if (runsFor === wfId || app.workflowSelected === wfId) {
        runs = list;
        if (preferredRunId) {
          const r = list.find((x) => x.id === preferredRunId);
          if (r && !app.wfLiveLogs[r.id] && r.log) app.wfLiveLogs[r.id] = r.log;
        }
      }
    } catch {
      // ignore transient refresh errors
    }
  }
  let selectedStep = $state<number | null>(null);
  let propsOpen = $state(false);
  let selectedEdge = $state<number | null>(null);
  let clipboard: WorkflowStep | null = null;
  let menu = $state<{ x: number; y: number; items: MenuItem[] } | null>(null);
  let triggerOpen = $state(false);
  let dlgEnvKey = $state("");
  let dlgEnvVal = $state("");
  const HINT_ENV = "{{env.X}}";
  const HINT_DATE = "{{date:yyyy-MM-dd}}";
  let nodeDlg = $state<number | null>(null);
  let viewMode = $state<"ui" | "canvas" | "code">("canvas");

  const selected = $derived(app.workflows.find((w) => w.id === app.workflowSelected) ?? null);
  const running = $derived(app.workflowSelected ? !!app.wfRunning[app.workflowSelected] : false);
  const hasCustomUi = $derived(!!(selected?.ui_html ?? "").trim());

  // 删除联动：侧栏或本页删除后 app.workflows 更新，这里自动清掉失效选中
  $effect(() => {
    const id = app.workflowSelected;
    if (id && !app.workflows.find((w) => w.id === id)) {
      app.workflowSelected = null;
      runs = [];
    }
  });

  // 选中变化时：先把上一个工作流的未保存修改落库，再重载{t("运行历史")}。
  // 只以“选中 id”为依赖，不追踪工作流深层内容。
  let runsFor = "";
  $effect(() => {
    const id = app.workflowSelected;
    openRun = null;
    selectedStep = null;
    propsOpen = false;
    untrack(() => void flushWorkflowSaves());
    if (!id) {
      runs = [];
      runsFor = "";
      return;
    }
    untrack(() => {
      const w = app.workflows.find((x) => x.id === id);
      viewMode = (w?.ui_html ?? "").trim() ? "ui" : "canvas";
      runsFor = id;
      void (async () => {
        try {
          const list = await api.runsList(id);
          if (runsFor === id) runs = list; // 忽略切换后才返回的旧结果
        } catch (e) {
          if (runsFor === id) toast("error", String(e));
        }
      })();
    });
  });

  // 自动保存（见 wf-autosave.svelte.ts）：深层内容与“已成功保存的基线”不一致时防抖落库；
  // 基线只在保存成功后前移，切换/离开时立即 flush，绝不在 cleanup 里丢弃计时器。
  let saveProblem = $state<string | null>(null);
  const unsaved = $derived(selected ? isDirty(selected.id) : false);
  $effect(() => {
    const w = selected;
    if (!w) {
      saveProblem = null;
      return;
    }
    const problem = trackWorkflowEdit(w);
    untrack(() => (saveProblem = problem));
  });
  onDestroy(() => {
    void flushWorkflowSaves();
  });

  $effect(() => {
    if (project) void refresh();
  });

  async function refresh() {
    const p = project;
    if (!p) return;
    try {
      await refreshWorkflows();
      const list = await api.contextsList(p.id);
      if (project?.id !== p.id) return; // 项目已切换，丢弃过期结果
      contexts = list.map((c) => ({ id: c.id, name: c.name }));
      if (app.workflowSelected && !app.workflows.find((w) => w.id === app.workflowSelected)) app.workflowSelected = null;
      if (!app.workflowSelected && app.workflows.length) app.workflowSelected = app.workflows[0].id;
    } catch (e) {
      toast("error", String(e));
    }
  }

  async function createWorkflow() {
    if (!project) return;
    const name = await promptDialog({ title: t("新建工作流"), label: t("工作流名称 *") });
    if (name === null || !name.trim()) return;
    try {
      const w = await api.workflowCreate({
        project_id: project.id,
        name: name.trim(),
        description: "",
        enabled: true,
        trigger_type: "manual",
        schedule: null,
        steps: [{ type: "start", name: "", x: 60, y: 40 }],
      });
      await refresh();
      app.workflowSelected = w.id;
    } catch (e) {
      toast("error", String(e));
    }
  }

  /** 立即保存：跳过防抖，等待落库完成后再提示（失败原因由自动保存模块提示）。 */
  async function save() {
    if (!selected) return;
    trackWorkflowEdit(selected);
    if (await flushWorkflowSaves()) toast("ok", t("已保存"));
  }

  async function del() {
    if (!selected || !(await confirmDialog({ title: t("删除工作流"), message: t("删除工作流「{name}」？运行历史将一并删除。", { name: selected.name }), danger: true, confirmText: t("删除") }))) return;
    const id = selected.id;
    try {
      forgetWorkflow(id);
      await api.workflowDelete(id);
      app.workflowSelected = null;
      await refresh();
    } catch (e) {
      toast("error", String(e));
    }
  }

  async function runNow(envOverrides?: Record<string, string>): Promise<boolean> {
    if (!selected) return false;
    const wfId = selected.id;
    const ok = await runWorkflowInteractive(wfId, envOverrides ? { envOverrides } : {});
    if (ok) {
      const rid = app.wfRunning[wfId] ?? null;
      if (rid) openRun = rid;
      void refreshRuns(wfId, rid);
    }
    return ok;
  }

  function applyUiEnvPatch(patch: Record<string, string>) {
    if (!selected) return;
    selected.env = { ...(selected.env ?? {}), ...patch };
    for (const st of selected.steps) {
      if (st.type === "env" && st.vars) {
        for (const [k, v] of Object.entries(patch)) {
          if (Object.prototype.hasOwnProperty.call(st.vars, k)) {
            st.vars[k] = v;
          }
        }
      }
    }
  }

  const SAMPLE_UI_HTML = `<div class="card">
  <div class="row" style="justify-content:space-between;margin-bottom:8px;">
    <div>
      <h3 id="wf-title" style="margin:0;">工具面板</h3>
      <p id="wf-desc" class="hint" style="margin:2px 0 0;">表单支持动态联动，点击运行后将参数实时传入工作流。</p>
    </div>
    <span id="status-badge" class="badge">就绪</span>
  </div>
  <div class="grid-2">
    <div class="field">
      <label for="mode">执行模式（动态联动）</label>
      <select id="mode">
        <option value="quick">快速模式</option>
        <option value="custom">自定义目录模式</option>
      </select>
    </div>
    <div class="field">
      <label for="target">目标名称（{{env.TARGET}}）</label>
      <input id="target" placeholder="例如：release" />
    </div>
  </div>
  <div id="custom-box" class="field" style="display:none;">
    <label for="out-dir">输出目录（{{env.OUT_DIR}}）</label>
    <div class="row">
      <input id="out-dir" style="flex:1;" placeholder="选择或输入目录路径" />
      <button id="pick-btn" class="btn sm" type="button">📁 选择目录</button>
    </div>
  </div>
  <div class="row" style="margin-top:8px;">
    <button id="run-btn" class="btn primary" type="button">▶ 运行工作流</button>
    <button id="stop-btn" class="btn danger" type="button" style="display:none;">■ 停止</button>
    <button id="save-btn" class="btn" type="button">保存为默认参数</button>
  </div>
</div>
<div class="card">
  <div class="row" style="justify-content:space-between;margin-bottom:6px;">
    <span class="dim" style="font-size:0.88em;">实时输出</span>
    <button id="copy-btn" class="btn sm" type="button">复制日志</button>
  </div>
  <pre id="log-box" style="min-height:120px;max-height:260px;">等待运行…</pre>
</div>
<script>
  const $ = (id) => document.getElementById(id);
  function syncLinkage() {
    $("custom-box").style.display = $("mode").value === "custom" ? "flex" : "none";
  }
  function collectEnv() {
    return {
      MODE: $("mode").value,
      TARGET: $("target").value.trim(),
      OUT_DIR: $("out-dir").value.trim(),
    };
  }
  function setRunning(running) {
    $("run-btn").disabled = running;
    $("stop-btn").style.display = running ? "inline-flex" : "none";
    $("status-badge").textContent = running ? "运行中…" : "就绪";
    $("status-badge").className = running ? "badge accent" : "badge";
  }
  $("mode").addEventListener("change", syncLinkage);
  $("pick-btn").addEventListener("click", async () => {
    const dir = await window.shidrive.pickFolder("选择输出目录");
    if (dir) $("out-dir").value = dir;
  });
  $("save-btn").addEventListener("click", async () => {
    await window.shidrive.setEnv(collectEnv());
    window.shidrive.toast("ok", "已保存为工作流默认参数");
  });
  $("run-btn").addEventListener("click", async () => {
    $("log-box").textContent = "";
    const env = collectEnv();
    await window.shidrive.setEnv(env);
    await window.shidrive.run(env);
  });
  $("stop-btn").addEventListener("click", () => window.shidrive.stop());
  $("copy-btn").addEventListener("click", async () => {
    await window.shidrive.copy($("log-box").textContent || "");
    window.shidrive.toast("ok", "已复制日志");
  });
  window.shidrive.onStatus((st) => setRunning(!!st.running));
  window.shidrive.onLog((_chunk, full) => {
    $("log-box").textContent = full;
    $("log-box").scrollTop = $("log-box").scrollHeight;
  });
  window.shidrive.getState().then((s) => {
    $("wf-title").textContent = s.workflowName || "工具面板";
    if (s.description) $("wf-desc").textContent = s.description;
    const all = Object.assign({}, s.stepEnv, s.env);
    if (all.MODE) $("mode").value = all.MODE;
    if (all.TARGET) $("target").value = all.TARGET;
    if (all.OUT_DIR || s.projectRoot) $("out-dir").value = all.OUT_DIR || s.projectRoot;
    syncLinkage();
    setRunning(!!s.running);
  });
<\/script>`;

  function insertSampleUi() {
    if (!selected) return;
    selected.ui_html = SAMPLE_UI_HTML;
    toast("ok", t("已插入示例自定义面板"));
  }

  async function stopRun() {
    if (!selected) return;
    const wfId = selected.id;
    const rid = app.wfRunning[wfId];
    if (!rid) return;
    try {
      await api.workflowStop(rid);
      void refreshRuns(wfId, rid);
    } catch (e) {
      toast("error", String(e));
    }
  }

  // ---------- steps / canvas ----------
  const NODE_W = 210;
  const NODE_H = 54;
  // 端口上下分布：输入=顶部中点(y+0)，输出=底部中点(y+nodeH)
  const nodeW = (st: WorkflowStep) => (st.type === "note" || st.type === "env" ? 290 : NODE_W);

  function estimateNodeH(st: WorkflowStep): number {
    if ((st.type === "note" || st.type === "env") && st.h) return Math.max(NODE_H, st.h);
    if (st.type === "env") {
      const count = Object.keys(st.vars ?? {}).length;
      return Math.max(NODE_H, 76 + count * 28);
    }
    if (st.type === "note") return 112;
    if (st.type === "balloon" && st.message) return 72;
    return NODE_H;
  }

  function nodeH(st: WorkflowStep, idx?: number): number {
    void nodeMeasureRev;
    if (canvasEl && idx !== undefined) {
      const el = canvasEl.querySelector(`.node[data-index="${idx}"]`) as HTMLElement | null;
      if (el && el.offsetHeight > 0) return el.offsetHeight;
    }
    return estimateNodeH(st);
  }

  function ensurePositions(w: Workflow) {
    // 旧数据兼容：补齐气泡节点新字段的默认值
    for (const st of w.steps) {
      if (st.type === "balloon") {
        if (st.click_action === undefined) st.click_action = "none";
        if (st.click_target === undefined) st.click_target = "";
        if (st.sound === undefined) st.sound = false;
      }
    }
    w.steps.forEach((s, i) => {
      if (!s.x && !s.y) {
        s.x = 40;
        s.y = 30 + i * (NODE_H + 46);
      }
    });
  }

  $effect(() => {
    if (selected) ensurePositions(selected);
  });

  function addStep(type: WorkflowStep["type"]) {
    if (!selected) return;
    if (type === "start" && selected.steps.some((s) => s.type === "start")) {
      toast("warn", t("已存在「开始」节点（工作流从该节点起跑）"));
      return;
    }
    const i = selected.steps.length;
    const base = { x: 60, y: 30 + i * (NODE_H + 46) };
    if (type === "shell")
      selected.steps.push({ type, name: "", command: "echo hello", cwd: "", shell: "cmd", timeout_sec: null, continue_on_error: false, ...base });
    else if (type === "agent") {
      if (!contexts.length) {
        toast("warn", t("请先创建上下文，Agent 节点需要绑定上下文"));
        return;
      }
      selected.steps.push({ type, name: "", context_id: contexts[0].id, agent_type: "codex", prompt: "", session_id: null, timeout_sec: null, continue_on_error: false, ...base });
    } else if (type === "assistant") selected.steps.push({ type, name: "", message: "", timeout_sec: null, continue_on_error: false, ...base });
    else if (type === "delay") selected.steps.push({ type, name: "", seconds: 5, ...base });
    else if (type === "env") selected.steps.push({ type, name: "", vars: {}, ...base });
    else if (type === "start") {
      selected.steps.unshift({ type, name: "", ...{ x: 60, y: 20 } });
      // unshift 后所有既有节点索引 +1，必须同步重映射已有连线并从开始节点连向原根节点
      selected.edges = (selected.edges ?? []).map((e) => ({ from: e.from + 1, to: e.to + 1 }));
      for (let k = 1; k < selected.steps.length; k++) {
        if (selected.steps[k].type === "note" || selected.steps[k].type === "start") continue;
        const hasIn = selected.edges.some((e) => e.to === k);
        if (!hasIn) addEdge(selected, 0, k);
      }
      selectedStep = 0;
      nodeDlg = 0;
      return;
    }
    else if (type === "note") selected.steps.push({ type, name: "", text: t("说明…"), ...base });
    else if (type === "balloon") selected.steps.push({ type, name: "", title: t("提醒"), message: "", click_action: "none", click_target: "", sound: false, ...base });
    const idx = selected.steps.length - 1;
    const source = selected.steps.findIndex((_, k) => k !== idx && !hasOutgoing(selected, k));
    if (source >= 0 && source !== idx) addEdge(selected, source, idx);
    selectedStep = idx;
    nodeDlg = idx;
  }

  function hasOutgoing(w: Workflow, i: number): boolean {
    return w.edges.some((e) => e.from === i);
  }

  function reaches(w: Workflow, from: number, target: number, seen: Set<number> = new Set()): boolean {
    if (from === target) return true;
    if (seen.has(from)) return false;
    seen.add(from);
    return w.edges.filter((e) => e.from === from).some((e) => reaches(w, e.to, target, seen));
  }

  function addEdge(w: Workflow, from: number, to: number) {
    if (from === to) return;
    if (reaches(w, to, from)) {
      toast("warn", t("不能创建循环连线"));
      return;
    }
    if (w.edges.some((e) => e.from === from && e.to === to)) return;
    // 没有显式连线时引擎按顺序执行（画布以虚线展示）；用户第一次手动连线前先把
    // 隐式顺序链落成真实连线，否则一连线，原来的整条执行顺序就悄悄消失了
    if (!w.edges.length) autoChain(w);
    if (w.edges.some((e) => e.from === from && e.to === to)) return;
    w.edges.push({ from, to });
  }

  function autoChain(w: Workflow) {
    w.steps.forEach((_, i) => {
      if (i > 0 && !w.edges.some((e) => e.from === i - 1 && e.to === i)) w.edges.push({ from: i - 1, to: i });
    });
  }

  function removeEdgeIdx(i: number) {
    if (!selected) return;
    selected.edges.splice(i, 1);
    selectedEdge = null;
  }

  function removeStep(i: number) {
    if (!selected) return;
    selected.steps.splice(i, 1);
    selected.edges = selected.edges
      .filter((e) => e.from !== i && e.to !== i)
      .map((e) => ({ from: e.from > i ? e.from - 1 : e.from, to: e.to > i ? e.to - 1 : e.to }));
    selectedStep = null;
    selectedEdge = null;
    nodeDlg = null;
  }

  function swapStep(i: number, j: number) {
    if (!selected || j < 0 || j >= selected.steps.length || i === j) return;
    // swap steps and remap edges so connections follow the nodes
    const steps = selected.steps;
    const edges = selected.edges;
    const remap = (x: number) => (x === i ? j : x === j ? i : x);
    selected.edges = edges.map((e) => ({ from: remap(e.from), to: remap(e.to) }));
    const tmp = steps[i];
    steps[i] = steps[j];
    steps[j] = tmp;
  }

  // ---------- drag handling (window-level so pointerup is always seen) ----------
  let dragging = $state<number | null>(null);
  let dragOff = { x: 0, y: 0 };
  let canvasEl: HTMLDivElement | null = $state(null);

  let resizing: { index: number; startH: number; startY: number } | null = null;
  function startStepResize(e: PointerEvent, i: number) {
    if (!selected) return;
    e.stopPropagation();
    e.preventDefault();
    const st = selected.steps[i] as WorkflowStep & { h?: number };
    const el = document.querySelector('.node[data-index="' + i + '"]') as HTMLElement | null;
    resizing = { index: i, startH: st.h ?? (el?.offsetHeight ?? 90), startY: e.clientY };
    const move = (ev: PointerEvent) => {
      if (!resizing) return;
      const step = selected?.steps[resizing.index] as (WorkflowStep & { h?: number }) | undefined;
      if (!step) return;
      step.h = Math.max(60, Math.min(600, Math.round(resizing.startH + (ev.clientY - resizing.startY))));
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      resizing = null;
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  }

  function nodeDown(e: PointerEvent, i: number) {
    if (!selected || e.button !== 0) return;
    selectedStep = i;
    selectedEdge = null;
    const s = selected.steps[i];
    dragging = i;
    // step.x/y are canvas-local: convert the viewport point via the canvas rect
    const rect = canvasEl?.getBoundingClientRect();
    const px = rect ? e.clientX - rect.left : e.clientX;
    const py = rect ? e.clientY - rect.top : e.clientY;
    dragOff = { x: px - s.x, y: py - s.y };
    window.addEventListener("pointermove", onWinMove);
    window.addEventListener("pointerup", onWinUp, { once: true });
  }

  function onWinMove(e: PointerEvent) {
    if (dragging === null || !selected) return;
    const s = selected.steps[dragging];
    const rect = canvasEl?.getBoundingClientRect();
    const px = rect ? e.clientX - rect.left : e.clientX;
    const py = rect ? e.clientY - rect.top : e.clientY;
    s.x = Math.max(0, px - dragOff.x);
    s.y = Math.max(0, py - dragOff.y);
  }

  function onWinUp() {
    dragging = null;
    window.removeEventListener("pointermove", onWinMove);
  }

  // ---------- connecting ----------
  let connecting = $state<number | null>(null);
  let mouse = $state({ x: 0, y: 0 });

  function onConnectMove(e: PointerEvent) {
    if (connecting === null) return;
    const rect = canvasEl?.getBoundingClientRect();
    if (rect) mouse = { x: e.clientX - rect.left, y: e.clientY - rect.top };
  }

  function onConnectUp(e: PointerEvent) {
    window.removeEventListener("pointermove", onConnectMove);
    const from = connecting;
    connecting = null;
    if (from === null || !selected) return;
    const el = document.elementFromPoint(e.clientX, e.clientY) as HTMLElement | null;
    const nodeEl = el?.closest(".node") as HTMLElement | null;
    if (nodeEl?.dataset.index) addEdge(selected, from, Number(nodeEl.dataset.index));
  }

  function portDown(e: PointerEvent, i: number) {
    e.stopPropagation();
    connecting = i;
    const rect = canvasEl?.getBoundingClientRect();
    mouse = rect ? { x: e.clientX - rect.left, y: e.clientY - rect.top } : { x: 0, y: 0 };
    window.addEventListener("pointermove", onConnectMove);
    window.addEventListener("pointerup", onConnectUp, { once: true });
  }

  // 正交折线：上游底部中点 → 垂直 → 水平 → 垂直 → 下游顶部中点（按实际节点高度）
  function edgePath(a: WorkflowStep, b: WorkflowStep, fromIdx?: number): string {
    const x1 = a.x + nodeW(a) / 2, y1 = a.y + nodeH(a, fromIdx), x2 = b.x + nodeW(b) / 2, y2 = b.y;
    if (Math.abs(x1 - x2) < 2) return `M ${x1} ${y1} L ${x2} ${y2}`;
    const my = Math.round((y1 + y2) / 2);
    return `M ${x1} ${y1} L ${x1} ${my} L ${x2} ${my} L ${x2} ${y2}`;
  }

  // 引擎在 edges 为空时按数组顺序执行：画布用虚线把这条隐式顺序画出来，
  // 避免「看起来没有连线、实际却会依次执行」的错觉（Agent 创建的工作流常见）
  const implicitEdges = $derived.by(() => {
    if (!selected || selected.edges.length || selected.steps.length < 2) return [];
    return selected.steps.slice(1).map((st, k) => edgePath(selected.steps[k], st, k));
  });
  const edges = $derived.by(() => {
    if (!selected) return [];
    return selected.edges
      .filter((e) => e.from < selected.steps.length && e.to < selected.steps.length)
      .map((e) => ({ e, d: edgePath(selected.steps[e.from], selected.steps[e.to], e.from) }));
  });

  // ---------- context menus ----------
  function nodeContextMenu(e: MouseEvent, i: number) {
    e.preventDefault();
    e.stopPropagation();
    selectedStep = i;
    selectedEdge = null;
    menu = {
      x: e.clientX,
      y: e.clientY,
      items: [
        { label: "✏️ 编辑节点", run: () => { selectedStep = i; nodeDlg = i; } },
        { label: "⧉ 复制节点", run: () => copyStep(i) },
        ...(clipboard ? [{ label: "📋 粘贴节点", run: () => pasteStep() }] : []),
        { label: "⚙ 自动重排全部节点", run: () => { if (selected) { autoLayout(selected); toast("ok", t("已按连线自动重排")); } } },
        "sep",
        { label: "🗑 删除节点", danger: true, run: () => removeStep(i) },
      ],
    };
  }

  function copyStep(i: number) {
    if (!selected) return;
    clipboard = JSON.parse(JSON.stringify(selected.steps[i]));
    toast("ok", t("节点已复制，画布空白处右键粘贴或 Ctrl+V"));
  }

  function pasteStep(atX?: number, atY?: number) {
    if (!selected || !clipboard) return;
    const step: WorkflowStep = JSON.parse(JSON.stringify(clipboard));
    const i = selected.steps.length;
    const pos = { x: (atX ?? 60) + 24, y: (atY ?? 60) + 24 };
    if (step.type === "shell" || step.type === "agent" || step.type === "assistant" || step.type === "delay" || step.type === "env") Object.assign(step, pos);
    const source = selected.steps.findIndex((_, k) => !hasOutgoing(selected, k));
    selected.steps.push(step);
    if (source >= 0 && source !== i) addEdge(selected, source, i);
    selectedStep = i;
    nodeDlg = i;
  }

  function edgeContextMenu(e: MouseEvent, i: number) {
    e.preventDefault();
    e.stopPropagation();
    selectedEdge = i;
    selectedStep = null;
    menu = { x: e.clientX, y: e.clientY, items: [{ label: "🗑 删除连线", danger: true, run: () => removeEdgeIdx(i) }] };
  }

  // 自动重排：按连线拓扑分层，从左到右、层内自上而下
  function autoLayout(w: Workflow) {
    const n = w.steps.length;
    const indeg = Array(n).fill(0);
    const outs: number[][] = Array.from({ length: n }, () => []);
    for (const e of w.edges) {
      if (e.from < n && e.to < n) {
        outs[e.from].push(e.to);
        indeg[e.to] += 1;
      }
    }
    const depth = Array(n).fill(-1);
    const roots = w.steps.map((_, i) => i).filter((i) => w.steps[i].type === "start" || indeg[i] === 0);
    const queue = roots.length ? [...new Set(roots)] : [0];
    queue.forEach((i) => (depth[i] = 0));
    const ordered: number[] = [];
    while (queue.length) {
      const i = queue.shift()!;
      ordered.push(i);
      for (const t of outs[i]) {
        const nd = depth[i] + 1;
        if (depth[t] < 0 || nd > depth[t]) depth[t] = nd;
        if (!ordered.includes(t) && !queue.includes(t)) queue.push(t);
      }
    }
    w.steps.forEach((_, i) => {
      if (!ordered.includes(i)) ordered.push(i);
    });
    const perLayer: Record<number, number[]> = {};
    for (const i of ordered) {
      const d = Math.max(0, depth[i] < 0 ? 0 : depth[i]);
      (perLayer[d] = perLayer[d] || []).push(i);
    }
    // 全局中心对齐规则：以最宽的一行决定内容水平中心，其余每行（单块或并行）
    // 累加块宽+间隙得到行宽，围绕同一中心对称摆放——单链的中线自然对齐，
    // 并行行的中心与上一行的中心重合，开始节点随全局中心定位。
    const GAP = 70;
    const V_GAP = 76;
    const layers = Object.keys(perLayer).map(Number).sort((a, b) => a - b);
    const rowWidth = (idxs: number[]) =>
      idxs.reduce((acc, i) => acc + nodeW(w.steps[i]), 0) + (idxs.length - 1) * GAP;
    const maxRow = Math.max(...layers.map((d) => rowWidth(perLayer[d])));
    let y = 40;
    layers.forEach((d) => {
      const idxs = perLayer[d];
      const rowW = rowWidth(idxs);
      let x = 60 + Math.round((maxRow - rowW) / 2);
      let layerH = NODE_H;
      idxs.forEach((i) => {
        const h = nodeH(w.steps[i], i);
        if (h > layerH) layerH = h;
        w.steps[i].x = x;
        w.steps[i].y = y;
        x += nodeW(w.steps[i]) + GAP;
      });
      y += layerH + V_GAP;
    });
  }

  function canvasContextMenu(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    const rect = canvasEl?.getBoundingClientRect();
    const px = rect ? e.clientX - rect.left : 60;
    const py = rect ? e.clientY - rect.top : 60;
    const items: MenuItem[] = [];
    if (selected) items.push({ label: "⚙ 自动重排全部节点", run: () => { autoLayout(selected); toast("ok", t("已按连线自动重排")); } });
    if (clipboard) items.push({ label: "⧉ 粘贴节点", run: () => pasteStep(px, py) });
    items.push(
      { label: "🔗 顺序连线", run: () => { if (selected) autoChain(selected); } },
      { label: "🧹 清空连线", run: () => { if (selected) { selected.edges = []; selectedEdge = null; } } },
    );
    menu = { x: e.clientX, y: e.clientY, items };
  }

  // ---------- keyboard ----------
  function isFormTarget(e: KeyboardEvent): boolean {
    const t = e.target as HTMLElement | null;
    return t?.tagName === "INPUT" || t?.tagName === "TEXTAREA" || t?.tagName === "SELECT" || t?.isContentEditable === true;
  }

  function onCanvasKeydown(e: KeyboardEvent) {
    if (isFormTarget(e)) return;
    if (e.key === "Escape" && nodeDlg !== null) {
      nodeDlg = null;
      return;
    }
    if (!selected) return;
    if (e.key === "Delete") {
      e.preventDefault();
      if (selectedEdge !== null) removeEdgeIdx(selectedEdge);
      else if (selectedStep !== null) removeStep(selectedStep);
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "c") {
      if (selectedStep !== null) {
        e.preventDefault();
        copyStep(selectedStep);
      }
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "v") {
      if (clipboard) {
        e.preventDefault();
        pasteStep();
      }
    } else if (e.key === "Escape") {
      selectedEdge = null;
      propsOpen = false;
    }
  }

  function setScheduleKind(kind: string) {
    if (!selected) return;
    selected.trigger_type = kind as "manual" | "schedule";
    if (kind === "schedule" && !selected.schedule) {
      selected.schedule = { kind: "daily", time: "09:00" };
      selected.enabled = true;
    }
    if (kind === "manual") selected.enabled = true;
  }

  function setSchedKind(kind: string) {
    if (!selected) return;
    const base = (selected.schedule as any) ?? {};
    if (kind === "interval") selected.schedule = { kind: "interval", every_minutes: base.every_minutes ?? 30 };
    else if (kind === "daily") selected.schedule = { kind: "daily", time: base.time ?? "09:00" };
    else if (kind === "weekly") selected.schedule = { kind: "weekly", weekdays: base.weekdays ?? [1, 2, 3, 4, 5], time: base.time ?? "09:00" };
    else if (kind === "once") selected.schedule = { kind: "once", at: base.at ?? "", ...(base.delete_after_run ? { delete_after_run: true } : {}) };
  }

  const WEEKDAYS = [
    { v: 1, n: "一" },
    { v: 2, n: "二" },
    { v: 3, n: "三" },
    { v: 4, n: "四" },
    { v: 5, n: "五" },
    { v: 6, n: "六" },
    { v: 7, n: "日" },
  ];

  // ---------- misc ----------
  const stepLabel: Record<string, string> = { start: "开始", note: "注释", balloon: "气泡", shell: "命令", agent: "Agent", assistant: "助手", delay: "等待", env: "变量" };
  const stepIcon: Record<string, string> = { start: "🚩", note: "📝", balloon: "🔔", shell: "▶", agent: "🤖", assistant: "💬", delay: "⏱", env: "🔧" };

  function envNewKey(step: { vars: Record<string, string> }): string {
    const base = "KEY";
    let i = 1;
    while (step.vars?.[base + (i > 1 ? i : "")] !== undefined) i++;
    return i > 1 ? base + i : base;
  }

  function envOutName(st: { name: string }, i: number): string {
    const key = st.name || "step" + (i + 1);
    return "{{env." + key + "_stdout}} / _stderr / _exit";
  }

  onMount(() => {
    window.addEventListener("keydown", onCanvasKeydown);
    return () => {
      window.removeEventListener("keydown", onCanvasKeydown);
    };
  });

  // 监听节点实际尺寸变化（如变量增删、注释拉伸），实时刷新连线底部端口
  $effect(() => {
    const el = canvasEl;
    const count = selected?.steps.length ?? 0;
    if (!el || !count) return;
    const ro = new ResizeObserver(() => {
      nodeMeasureRev += 1;
    });
    const nodes = el.querySelectorAll(".node");
    nodes.forEach((n) => ro.observe(n));
    return () => ro.disconnect();
  });

  // wf://log 与 wf://status 的监听在 events.ts 全局注册（切页不丢状态）。
  // 这里做视图联动：新运行立即刷新历史并展开日志；运行结束/停止后再次刷新历史。
  let prevRunId: string | null = null;
  $effect(() => {
    const wfId = app.workflowSelected;
    const cur = wfId ? app.wfRunning[wfId] ?? null : null;
    if (cur && wfId) {
      openRun = cur;
      if (cur !== prevRunId) {
        void refreshRuns(wfId, cur);
      }
    } else if (prevRunId && wfId) {
      void refreshRuns(wfId, prevRunId);
    }
    prevRunId = cur;
  });

  // 切换展开的运行记录时重置“贴底跟随”并滚到最新日志底部
  $effect(() => {
    const rid = openRun;
    if (!rid) return;
    rlogPinned = true;
    void tick().then(() => {
      if (rlogEl && rlogPinned) rlogEl.scrollTop = rlogEl.scrollHeight;
    });
  });

  // 长日志输出时，只要用户停留在底部附近就自动贴底滚动
  const activeRunLog = $derived.by(() => {
    if (!openRun) return "";
    return app.wfLiveLogs[openRun] ?? runs.find((x) => x.id === openRun)?.log ?? "";
  });
  $effect(() => {
    void activeRunLog;
    if (!openRun || !rlogPinned) return;
    void tick().then(() => {
      if (rlogEl && rlogPinned) rlogEl.scrollTop = rlogEl.scrollHeight;
    });
  });

  function onRunLogScroll(e: Event) {
    const el = e.currentTarget as HTMLPreElement;
    rlogPinned = el.scrollHeight - el.scrollTop - el.clientHeight <= 28;
  }
</script>

<div class="wfview">
  {#if project}
    <div class="detail">
      {#if selected}
        <div class="head">
          <input class="name-input" bind:value={selected.name} placeholder={t("工作流名称")} />
          <div class="trigger-wrap">
            <!-- 按钮文字固定，弹窗锚点不随触发描述长度移动；描述放在按钮右侧 -->
            <button class="btn" onclick={() => (triggerOpen = !triggerOpen)}>⚡ {t("触发配置")}</button>
            {#if triggerOpen}
              <div class="popover">
                <div class="row">
                  <label><input type="radio" checked={selected.trigger_type === "manual"} onchange={() => setScheduleKind("manual")} /> {t("手动")}</label>
                  <label><input type="radio" checked={selected.trigger_type === "schedule"} onchange={() => setScheduleKind("schedule")} /> {t("定时")}</label>
                  <label class="toggle"><input type="checkbox" bind:checked={selected.enabled} disabled={selected.trigger_type !== "schedule"} /> {t("启用")}</label>
                </div>
                {#if selected.trigger_type === "schedule"}
                  <div class="row sched">
                    <select value={selected.schedule?.kind ?? "daily"} onchange={(e) => setSchedKind((e.target as HTMLSelectElement).value)}>
                      <option value="interval">{t("固定间隔")}</option>
                      <option value="daily">{t("每天")}</option>
                      <option value="weekly">{t("每周")}</option>
                      <option value="once">{t("单次")}</option>
                    </select>
                    {#if selected.schedule?.kind === "interval"}
                      <span>{t("每")}</span>
                      <input class="num" type="number" min="1" bind:value={(selected.schedule as any).every_minutes} />
                      <span>{t("分钟")}</span>
                    {:else if selected.schedule?.kind === "daily"}
                      <input class="time" type="time" bind:value={(selected.schedule as any).time} />
                    {:else if selected.schedule?.kind === "weekly"}
                      {#each WEEKDAYS as d (d.v)}
                        <label class="wd" class:on={((selected.schedule as any).weekdays ?? []).includes(d.v)}>
                          <input
                            type="checkbox"
                            checked={((selected.schedule as any).weekdays ?? []).includes(d.v)}
                            onchange={(e) => {
                              const arr: number[] = ((selected.schedule as any).weekdays ??= []);
                              const i = arr.indexOf(d.v);
                              if ((e.target as HTMLInputElement).checked && i < 0) arr.push(d.v);
                              if (!(e.target as HTMLInputElement).checked && i >= 0) arr.splice(i, 1);
                            }}
                          />{t(d.n)}
                        </label>
                      {/each}
                      <input class="time" type="time" bind:value={(selected.schedule as any).time} />
                    {:else if selected.schedule?.kind === "once"}
                      <!-- datetime-local 只认 YYYY-MM-DDTHH:MM；存储/后端使用 YYYY-MM-DD HH:MM，这里双向转换 -->
                      <input
                        class="time"
                        type="datetime-local"
                        bind:value={() => onceToInput((selected!.schedule as { at: string }).at), (v: string) => ((selected!.schedule as { at: string }).at = onceFromInput(v))}
                      />
                      <label class="toggle" title={t("仅在定时触发且执行成功后自动删除该工作流；失败、被停止或手动运行时保留")}>
                        <input
                          type="checkbox"
                          bind:checked={() => !!(selected!.schedule as { delete_after_run?: boolean }).delete_after_run, (v: boolean) => ((selected!.schedule as { delete_after_run?: boolean }).delete_after_run = v)}
                        />
                        {t("执行后销毁")}
                      </label>
                    {/if}
                  </div>
                  {#if saveProblem}
                    <p class="next warn">⚠ {t("尚未保存：{reason}", { reason: saveProblem })}</p>
                  {:else}
                    <p class="next">{t("下次运行：{time}", { time: selected.next_run_at ?? "—" })}{#if unsaved} · {t("保存中…")}{/if}</p>
                  {/if}
                {/if}
                <button class="btn sm primary" onclick={() => { triggerOpen = false; void save(); }}>{t("应用")}</button>
              </div>
            {/if}
          </div>
          {#if selected.trigger_type === "schedule" && selected.enabled}
            <span class="badge accent" title={t("下次触发")}>⏰ {scheduleText(selected.schedule)} · {t("下次 {time}", { time: selected.next_run_at ?? "—" })}</span>
          {:else if selected.trigger_type === "schedule"}
            <span class="badge">⏰ {scheduleText(selected.schedule)} · {t("已停用")}</span>
          {:else}
            <span class="badge">{t("手动")}</span>
          {/if}
          {#if saveProblem}
            <span class="badge warn" title={saveProblem}>⚠ {t("未保存")}</span>
          {:else if unsaved}
            <span class="badge" title={t("修改将在停止输入后自动保存")}>{t("保存中…")}</span>
          {/if}
          <span class="spacer"></span>
          {#if running}
            <button class="btn danger" onclick={stopRun}>■ {t("停止")}</button>
          {:else}
            <button class="btn primary" onclick={() => void runNow()}>▶ {t("运行")}</button>
          {/if}
          <button class="btn" onclick={save}>{t("保存")}</button>
          <button class="btn danger" onclick={del}>{t("删除")}</button>
        </div>

        <div class="canvas-row">
          <div class="canvas-col">
            <div class="canvas-toolbar">
              <div class="mode-tabs" role="tablist">
                <button class="mode-tab" class:active={viewMode === "ui"} onclick={() => (viewMode = "ui")}>
                  🧰 {t("工具面板")}{#if hasCustomUi}<span class="dot-on"></span>{/if}
                </button>
                <button class="mode-tab" class:active={viewMode === "canvas"} onclick={() => (viewMode = "canvas")}>
                  🧩 {t("画布编排")}
                </button>
                <button class="mode-tab" class:active={viewMode === "code"} onclick={() => (viewMode = "code")}>
                  {"</>"} {t("面板源码")}
                </button>
              </div>
              <span class="spacer"></span>
              {#if viewMode === "canvas"}
                <button class="btn sm" onclick={() => addStep("start")}>🚩 {t("开始")}</button>
                <button class="btn sm" onclick={() => addStep("note")}>📝 {t("注释")}</button>
                <button class="btn sm" onclick={() => addStep("shell")}>＋ {t("命令")}</button>
                <button class="btn sm" onclick={() => addStep("agent")}>＋ Agent</button>
                <button class="btn sm" onclick={() => addStep("assistant")} title={t("交给全局助手：相当于给助手发一条消息")}>💬 {t("助手")}</button>
                <button class="btn sm" onclick={() => addStep("delay")}>＋ {t("等待")}</button>
                <button class="btn sm" onclick={() => addStep("env")}>＋ {t("变量")}</button>
                <button class="btn sm" onclick={() => addStep("balloon")}>🔔 {t("气泡")}</button>
              {:else if viewMode === "code"}
                <button class="btn sm" onclick={insertSampleUi}>✨ {t("插入联动模板")}</button>
                <button class="btn sm primary" onclick={() => (viewMode = "ui")}>👁 {t("预览面板")}</button>
                {#if hasCustomUi}
                  <button class="btn sm danger" onclick={() => { if (selected) selected.ui_html = ""; }}>{t("清空")}</button>
                {/if}
              {/if}
            </div>
            {#if viewMode === "ui"}
              {#if hasCustomUi}
                {#key selected.id}
                  <WorkflowUiHost
                    workflow={selected}
                    projectRoot={project?.root_path ?? ""}
                    {running}
                    runId={app.wfRunning[selected.id] ?? openRun}
                    runStatus={running ? "running" : (runs.find((r) => r.id === openRun)?.status ?? runs[0]?.status ?? "idle")}
                    {runs}
                    liveLog={activeRunLog}
                    onRun={runNow}
                    onStop={stopRun}
                    onSetEnv={applyUiEnvPatch}
                  />
                {/key}
              {:else}
                <div class="ui-empty">
                  <div class="ui-empty-title">🧰 {t("尚未配置自定义工具面板")}</div>
                  <p class="hint">{t("你可以让 Agent 通过 MCP（ui_theme_get + workflow_update 的 ui_html）为该工作流生成贴合当前主题的联动表单/小工具，或直接插入示例模板体验。")}</p>
                  <div class="row" style="justify-content:center;margin-top:8px;">
                    <button class="btn primary" onclick={() => { insertSampleUi(); viewMode = "ui"; }}>✨ {t("生成联动示例面板")}</button>
                    <button class="btn" onclick={() => (viewMode = "code")}>{"</>"} {t("手动编写面板源码")}</button>
                  </div>
                </div>
              {/if}
            {:else if viewMode === "code"}
              <div class="ui-code-wrap">
                <div class="hint ui-code-hint">
                  {t("支持纯 HTML / CSS / JS，自动继承使驾当前主题 CSS 变量（var(--bg-panel) / var(--accent) 等），通过 window.shidrive（getState / setEnv / run / stop / pickFolder / onLog / onStatus）与工作流联动。")}
                </div>
                <textarea
                  class="ui-code-editor mono"
                  spellcheck="false"
                  placeholder={t("粘贴或让 Agent 生成工作流自定义交互面板 HTML…")}
                  bind:value={() => selected!.ui_html ?? "", (v: string) => (selected!.ui_html = v)}
                ></textarea>
              </div>
            {:else}
            <div
              class="canvas"
              role="application"
              tabindex="0"
              bind:this={canvasEl}
              oncontextmenu={canvasContextMenu}
            >
              {#if selected.steps.length === 0}
                <div class="empty">{t("画布为空：从上方添加第一个节点")}</div>
              {/if}
              <svg class="edges">
                {#each implicitEdges as d, k (k)}
                  <path class="edge implicit" {d}><title>{t("未设置连线：按节点顺序执行（手动连线后以连线为准）")}</title></path>
                {/each}
                {#each edges as e, i (i)}
                  <path
                    class="edge-hit"
                    class:sel={selectedEdge === i}
                    d={e.d}
                    onclick={() => { selectedEdge = i; selectedStep = null; }}
                    ondblclick={() => removeEdgeIdx(i)}
                    oncontextmenu={(ev) => edgeContextMenu(ev, i)}
                  />
                  <path class="edge" class:danger={selectedEdge === i} d={e.d} />
                  <circle cx={selected.steps[e.e.to].x + nodeW(selected.steps[e.e.to]) / 2} cy={selected.steps[e.e.to].y} r="3.5" class="dotp" />
                  <polygon
                    class="arrow"
                    points="{selected.steps[e.e.to].x + nodeW(selected.steps[e.e.to]) / 2},{selected.steps[e.e.to].y - 1} {selected.steps[e.e.to].x + nodeW(selected.steps[e.e.to]) / 2 - 4.5},{selected.steps[e.e.to].y - 9} {selected.steps[e.e.to].x + nodeW(selected.steps[e.e.to]) / 2 + 4.5},{selected.steps[e.e.to].y - 9}"
                  />
                {/each}
                {#if connecting !== null && selected}
                  {@const a = selected.steps[connecting]}
                  <path
                    class="edge connecting"
                    d="M {a.x + nodeW(a) / 2} {a.y + nodeH(a, connecting)} L {mouse.x} {mouse.y}"
                  />
                {/if}
              </svg>
              {#each selected.steps as step, i (i)}
                <div
                  class="node"
                  class:sel={selectedStep === i}
                  data-index={i}
                  style="left:{step.x}px; top:{step.y}px; width:{step.type === "note" || step.type === "env" ? 290 : NODE_W}px;{(step.type === "note" || step.type === "env") && step.h ? `height:${step.h}px` : ""}"
                  onpointerdown={(e) => nodeDown(e, i)}
                  ondblclick={(e) => { e.stopPropagation(); selectedStep = i; selectedEdge = null; nodeDlg = i; }}
                  oncontextmenu={(e) => nodeContextMenu(e, i)}
                >
                  {#if step.type !== "start"}
                    <div class="port-in" title={t("输入")}></div>
                  {/if}
                  {#if step.type === "note" || step.type === "env"}
                    <div
                      class="rsz"
                      title={t("拖拽调整高度")}
                      onpointerdown={(e) => startStepResize(e, i)}
                    ></div>
                  {/if}
                  <div class="nhead">
                    <span class="nnum">{i + 1}</span>
                    <span class="nicon">{stepIcon[step.type]}</span>
                    <span class="ntype">{t(stepLabel[step.type] ?? step.type)}</span>
                    <span class="spacer"></span>
                    <button class="ghost-xs" title={t("删除")} onclick={(e) => { e.stopPropagation(); removeStep(i); }}>✕</button>
                  </div>
                  <div class="nbody">
                    {#if step.type === "start"}
                      {step.name || t("开始")}
                    {:else if step.type === "note"}
                      <textarea
                        class="note-edit"
                        rows="3"
                        placeholder={t("写点说明…")}
                        bind:value={step.text}
                        onclick={(e) => e.stopPropagation()}
                        onpointerdown={(e) => e.stopPropagation()}
                        ondblclick={(e) => e.stopPropagation()}
                      ></textarea>
                    {:else if step.type === "balloon"}
                      <span class="balloon-line">🔔 {step.title || t("提醒")}</span>
                      {#if step.message}<div class="env-line dim2">{step.message}</div>{/if}
                    {:else if step.type === "shell"}
                      {step.name || firstLineOf(step.command)}
                    {:else if step.type === "agent"}
                      {step.name || ((contexts.find((c) => c.id === step.context_id)?.name ?? t("未知上下文")) + " · " + (step.agent_type))}
                      {step.session_id ? "" : " · " + t("临时")}
                    {:else if step.type === "assistant"}
                      {step.name || firstLineOf(step.message) || t("全局助手")}
                      {#if step.by_assistant}<span class="dim2"> · {t("助手创建")}</span>{/if}
                    {:else if step.type === "delay"}
                      {t("等待 {seconds} 秒", { seconds: step.seconds })}
                    {:else if step.type === "env"}
                      <div class="env-lines">
                        {#each Object.entries(step.vars ?? {}) as [k, v] (k)}
                          <div class="env-row">
                            <span class="env-k" title={k}>{step.labels?.[k] || k}</span>=<input class="env-input" bind:value={step.vars[k]} onclick={(e) => e.stopPropagation()} onpointerdown={(e) => e.stopPropagation()} ondblclick={(e) => e.stopPropagation()} />
                            <button class="ghost-xs" title={t("删除 {name}", { name: step.labels?.[k] || k })} onclick={(e) => { e.stopPropagation(); delete step.vars[k]; }}>✕</button>
                          </div>
                        {/each}
                        <button class="env-add" onclick={(e) => { e.stopPropagation(); const key = envNewKey(step); if (key) step.vars[key] = ""; }}>＋ {t("添加")}</button>
                      </div>
                    {/if}
                  </div>
                  <div
                    class="port-out"
                    title={t("拖到目标节点连线")}
                    onpointerdown={(e) => portDown(e, i)}
                  ></div>
                </div>
              {/each}
            </div>
            {/if}
          </div>

          <aside class="runs-col">
            <section class="card runs">
              <h3 class="runs-head">{t("运行历史")}<span class="runs-cap">{t("仅保留最近 {count} 条", { count: RUN_HISTORY_LIMIT })}</span></h3>
              <div class="runlist">
                {#each runs as r (r.id)}
                  <div class="run">
                    <button class="rhead" onclick={() => (openRun = openRun === r.id ? null : r.id)}>
                      <span class="badge {r.status === 'success' ? 'ok' : r.status === 'running' ? 'accent' : r.status === 'stopped' ? 'warn' : 'danger'}">
                        {t({ running: "运行中", success: "成功", failed: "失败", stopped: "已停止" }[r.status] ?? r.status)}
                      </span>
                      <span class="rtime">{r.started_at.slice(5, 16)} · {t(r.trigger === "manual" ? "手动" : "定时")}</span>
                    </button>
                    {#if openRun === r.id}
                      <pre class="rlog" bind:this={rlogEl} onscroll={onRunLogScroll}>{(app.wfLiveLogs[r.id] ?? r.log) || t("（暂无日志）")}</pre>
                    {/if}
                  </div>
                {:else}
                  <p class="none">{t("暂无运行记录")}</p>
                {/each}
              </div>
            </section>
          </aside>
        </div>
      {:else}
        <div class="empty" style="flex:1">{t("选择或创建一个工作流")}</div>
      {/if}
    </div>
  {:else}
    <div class="empty" style="flex:1">{t("先选择项目")}</div>
  {/if}
</div>

{#if menu}
  <ContextMenu x={menu.x} y={menu.y} items={menu.items} onclose={() => (menu = null)} />
{/if}

{#if nodeDlg !== null && selected && selected.steps[nodeDlg]}
  {@const st = selected.steps[nodeDlg]}
  {@const idx = nodeDlg}
  <div class="modal-backdrop">
    <div class="modal" style="min-width: 560px" role="dialog" aria-label={t("编辑节点")}>
      <header>
        {t("编辑节点 — {type} {number}", { type: t(stepLabel[st.type] ?? st.type), number: idx + 1 })}
        <button class="btn ghost sm" onclick={() => (nodeDlg = null)}>✕</button>
      </header>
      <div class="body col">
        {#if st.type === "start"}
          <div class="field"><label>{t("节点名（可留空）")}</label><input bind:value={st.name} placeholder={t("开始")} /></div>
          <p class="hint">{t("工作流从「开始」节点起跑；从它连线到后续节点。")}</p>
        {:else if st.type === "note"}
          <div class="field"><label>{t("标题（可留空）")}</label><input bind:value={st.name} /></div>
          <div class="field"><label>{t("注释内容（画布上可直接编辑）")}</label><textarea rows="4" bind:value={st.text}></textarea></div>
          <p class="hint">{t("注释节点不执行，仅用于说明工作流的作用与用法。")}</p>
        {:else if st.type === "balloon"}
          <div class="field"><label>{t("节点名（可留空）")}</label><input bind:value={st.name} /></div>
          <div class="field"><label>{t("标题")}</label><input bind:value={st.title} placeholder={t("如：构建完成")} /></div>
          <div class="field"><label>{t("内容（支持插值）")}</label><textarea rows="2" bind:value={st.message}></textarea></div>
          <div class="srow">
            <div class="field"><label>{t("点击行为")}</label>
              <select bind:value={st.click_action}>
                <option value="none">{t("无动作")}</option>
                <option value="open">{t("打开目录或文件位置")}</option>
                <option value="url">{t("浏览器打开 URL")}</option>
              </select>
            </div>
            <div class="field grow"><label>{t("点击目标（目录路径 或 http(s):// 链接，支持插值）")}</label><input class="grow" bind:value={st.click_target} placeholder={st.click_action === "url" ? "https://…" : t("{variable} 或 {path}", { variable: "{{var.build_dir}}", path: "D:\\dist" })} /></div>
          </div>
          <label class="toggle"><input type="checkbox" bind:checked={st.sound} /> {t("气泡伴随提示音")}</label>
          <p class="hint">{t("运行到该节点时在屏幕右下角弹出使驾通知；提醒失败不会中断工作流。")}</p>
        {:else if st.type === "shell"}
          <div class="field"><label>{t("节点名（可留空，显示在画布与日志中）")}</label><input bind:value={st.name} placeholder={t("如：构建 / 下载文件")} /></div>
          <div class="field"><label>{t("命令")}</label><textarea rows="3" class="mono" bind:value={st.command}></textarea></div>
          <div class="srow">
            <div class="field"><label>{t("解释器")}</label>
              <select bind:value={st.shell}>
                <option value="cmd">cmd</option>
                <option value="powershell">powershell</option>
                <option value="python">{t("python（设置里配置解释器）")}</option>
              </select>
            </div>
            <div class="field grow"><label>{t("工作目录（留空=项目根）")}</label><input class="grow" bind:value={st.cwd} placeholder={t("{variable} 或绝对路径", { variable: "{{env.__root__}}" })} /></div>
          </div>
          <div class="srow">
            <div class="field"><label>{t("超时秒（留空不限）")}</label><input class="num" type="number" min="0" value={st.timeout_sec ?? ""} oninput={(e) => (st.timeout_sec = (e.target as HTMLInputElement).value ? Number((e.target as HTMLInputElement).value) : null)} /></div>
            <label class="toggle"><input type="checkbox" bind:checked={st.continue_on_error} /> {t("失败继续")}</label>
          </div>
          <p class="hint">{t("输出变量：{variables}", { variables: envOutName(st, idx) })}</p>
        {:else if st.type === "agent"}
          <div class="field"><label>{t("节点名")}</label><input bind:value={st.name} placeholder={t("可留空")} /></div>
          <div class="srow">
            <div class="field"><label>{t("上下文")}</label>
              <select bind:value={st.context_id}>
                {#each contexts as c (c.id)}
                  <option value={c.id}>{c.name}</option>
                {/each}
              </select>
            </div>
            <div class="field"><label>Agent</label>
              <select bind:value={st.agent_type}>
                {#each app.agents as a (a.id)}
                  <option value={a.id}>{a.name}</option>
                {/each}
                {#if st.agent_type && !app.agents.some((a) => a.id === st.agent_type)}
                  <option value={st.agent_type}>{st.agent_type}</option>
                {/if}
              </select>
            </div>
            <div class="field grow"><label>{t("会话 ID（留空=新建临时会话）")}</label><input bind:value={st.session_id} placeholder={t("留空 = 临时会话")} /></div>
          </div>
          <div class="field"><label>{t("提示词")}</label><textarea rows="3" bind:value={st.prompt}></textarea></div>
          <div class="srow">
            <div class="field"><label>{t("超时秒")}</label><input class="num" type="number" min="0" value={st.timeout_sec ?? ""} oninput={(e) => (st.timeout_sec = (e.target as HTMLInputElement).value ? Number((e.target as HTMLInputElement).value) : null)} /></div>
            <label class="toggle"><input type="checkbox" bind:checked={st.continue_on_error} /> {t("失败继续")}</label>
          </div>
        {:else if st.type === "assistant"}
          <div class="field"><label>{t("节点名（可留空）")}</label><input bind:value={st.name} placeholder={t("如：日报总结")} /></div>
          <div class="field"><label>{t("发给助手的内容（支持插值）")}</label><textarea rows="4" bind:value={st.message} placeholder={t("如：看看 {variable} 的构建结果，告诉我有没有问题", { variable: "{{env.build_stdout}}" })}></textarea></div>
          <div class="srow">
            <div class="field"><label>{t("超时秒（留空=600）")}</label><input class="num" type="number" min="0" value={st.timeout_sec ?? ""} oninput={(e) => (st.timeout_sec = (e.target as HTMLInputElement).value ? Number((e.target as HTMLInputElement).value) : null)} /></div>
            <label class="toggle"><input type="checkbox" bind:checked={st.continue_on_error} /> {t("失败继续")}</label>
          </div>
          {#if st.by_assistant}<p class="hint">{t("这是全局助手给自己设的定时：到点唤醒她，按这段话行动。")}</p>{/if}
          <p class="hint">{t("运行到该节点时相当于给全局助手发一条消息（带人设与长期记忆），回复显示在助手气泡里；需已启用全局助手且使驾界面在运行。")}</p>
          <p class="hint">{t("输出变量：{variables}", { variables: "{{env." + (st.name || "step" + (idx + 1)) + "_reply}}" })}</p>
        {:else if st.type === "delay"}
          <div class="srow">
            <span>{t("等待")}</span>
            <input class="num" type="number" min="1" bind:value={(st as any).seconds} />
            <span>{t("秒")}</span>
          </div>
        {:else if st.type === "env"}
          <p class="hint">{t("在节点上直接配置变量：")}</p>
          {#each Object.entries(st.vars ?? {}) as [k, v] (k)}
            <div class="kv">
              <input class="kn" value={k} readonly title={k} />
              <input class="klabel" placeholder={t("备注（画布优先显示）")} value={st.labels?.[k] ?? ""} oninput={(ev) => { if (!st.labels) st.labels = {}; st.labels[k] = (ev.target as HTMLInputElement).value; }} />
              <span>=</span>
              <input bind:value={st.vars[k]} />
              <button class="btn ghost sm" onclick={() => delete st.vars[k]}>✕</button>
            </div>
          {:else}
            <p class="none">{t("无变量")}</p>
          {/each}
          <div class="kv add">
            <input class="kn" placeholder={t("变量名")} bind:value={dlgEnvKey} />
            <span>=</span>
            <input placeholder={t("值，可用 {env} 或 {date}", { env: HINT_ENV, date: HINT_DATE })} bind:value={dlgEnvVal} />
            <button class="btn sm" onclick={() => { if (dlgEnvKey.trim()) { st.vars[dlgEnvKey.trim()] = dlgEnvVal; dlgEnvKey = ""; dlgEnvVal = ""; } }}>{t("添加")}</button>
          </div>
        {/if}
      </div>
      <footer>
        <button class="btn" onclick={() => (nodeDlg = null)}>{t("取消")}</button>
        <button class="btn primary" onclick={() => { nodeDlg = null; void save(); }}>{t("完成并保存")}</button>
      </footer>
    </div>
  </div>
{/if}

<style>
  .wfview {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  .detail {
    display: flex;
    flex-direction: column;
    min-height: 0;
    flex: 1;
  }
  .head {
    display: flex;
    gap: 10px;
    align-items: center;
    padding: 10px 16px;
    border-bottom: 1px solid var(--border-soft);
    flex-wrap: wrap;
  }
  .name-input {
    width: 220px;
    font-weight: 600;
    background: transparent;
    border-color: transparent;
  }
  .name-input:hover,
  .name-input:focus {
    background: var(--bg-elev);
    border-color: var(--border);
  }
  .spacer {
    flex: 1;
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  .trigger-wrap {
    position: relative;
  }
  .popover {
    position: absolute;
    top: calc(100% + 8px);
    left: 0;
    z-index: 60;
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    box-shadow: var(--shadow);
    padding: 14px;
    min-width: 420px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 14px;
    flex-wrap: wrap;
  }
  .row label {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .toggle {
    color: var(--text-dim);
    font-size: 0.9em;
  }
  .sched select,
  .sched input {
    padding: 4px 8px;
  }
  .num {
    width: 90px;
  }
  .time {
    width: 170px;
  }
  .wd {
    padding: 2px 7px;
    border: 1px solid var(--border);
    border-radius: 6px;
    font-size: 0.86em;
    color: var(--text-dim);
    cursor: pointer;
  }
  .wd.on {
    border-color: var(--accent);
    color: var(--accent);
  }
  .wd input {
    display: none;
  }
  .next {
    font-size: 0.85em;
    color: var(--text-faint);
  }
  .next.warn {
    color: var(--warn);
  }
  .canvas-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 300px;
    gap: 14px;
    padding: 14px 16px;
    flex: 1;
    min-height: 0;
  }
  @media (max-width: 1360px) {
    .canvas-row {
      grid-template-columns: 1fr;
    }
    .runs-col {
      order: 2;
      height: min(480px, 60vh);
    }
  }
  .canvas-col {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: 0;
    min-height: 420px;
  }
  .card {
    background: var(--bg-panel);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius);
    padding: 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  /* 运行历史：卡片占满右列高度，滚动只发生在卡片内的 .runlist 里，
     记录再多也不会溢出卡片背景 */
  .runs-col {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
  }
  .runs-col .card.runs {
    flex: 1;
    min-height: 0;
  }
  .runs-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 8px;
    flex-shrink: 0;
  }
  .runs-cap {
    font-size: 0.85em;
    font-weight: normal;
    color: var(--text-faint);
  }
  .card h3 {
    font-size: 0.9em;
    color: var(--text-dim);
  }
  .canvas-toolbar {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .mode-tabs {
    display: inline-flex;
    align-items: center;
    background: var(--bg-panel);
    border: 1px solid var(--border-soft);
    border-radius: calc(var(--radius) * 0.8);
    padding: 2px;
    gap: 2px;
  }
  .mode-tab {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 10px;
    border-radius: calc(var(--radius) * 0.65);
    font-size: 0.84em;
    color: var(--text-dim);
    background: transparent;
    border: none;
    cursor: pointer;
    transition: background 0.12s, color 0.12s;
  }
  .mode-tab:hover {
    color: var(--text);
  }
  .mode-tab.active {
    background: var(--bg-elev2);
    color: var(--text);
    font-weight: 500;
  }
  .dot-on {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent);
  }
  .ui-empty {
    flex: 1;
    min-height: 360px;
    background: var(--bg-panel);
    border: 1px dashed var(--border);
    border-radius: var(--radius);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 28px;
    text-align: center;
  }
  .ui-empty-title {
    font-size: 1.02em;
    font-weight: 600;
    color: var(--text);
  }
  .ui-code-wrap {
    flex: 1;
    min-height: 380px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .ui-code-hint {
    padding: 8px 10px;
    background: var(--bg-panel);
    border: 1px solid var(--border-soft);
    border-radius: calc(var(--radius) * 0.75);
    line-height: 1.45;
  }
  .ui-code-editor {
    flex: 1;
    min-height: 340px;
    resize: none;
    background: var(--code-bg);
    color: var(--text);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 12px 14px;
    font-size: 0.86em;
    line-height: 1.5;
  }
  .hint {
    color: var(--text-faint);
    font-size: 0.82em;
  }
  .canvas {
    position: relative;
    background:
      radial-gradient(circle, color-mix(in srgb, var(--border) 55%, transparent) 1px, transparent 1px) 0 0 / 22px 22px,
      var(--bg-panel);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius);
    min-height: 380px;
    flex: 1;
    overflow: auto;
    touch-action: none;
  }
  .edges {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    pointer-events: none;
    overflow: visible;
  }
  .edge {
    fill: none;
    stroke: var(--accent);
    stroke-width: 2;
    stroke-linejoin: round;
    stroke-linecap: round;
    opacity: 0.7;
    pointer-events: none;
  }
  .edge.implicit {
    stroke-dasharray: 6 6;
    opacity: 0.55;
    pointer-events: stroke;
  }
  .edge-hit {
    fill: none;
    stroke: transparent;
    stroke-width: 16;
    cursor: pointer;
    pointer-events: stroke;
  }
  .edge-hit:hover {
    stroke: color-mix(in srgb, var(--accent) 25%, transparent);
  }
  .edge-hit.sel {
    stroke: color-mix(in srgb, var(--warn) 30%, transparent);
  }
  .edge.sel {
    stroke: var(--warn);
    opacity: 1;
  }
  .edge.danger {
    stroke: var(--danger);
    opacity: 1;
  }
  .edge.connecting {
    stroke-dasharray: 6 4;
    opacity: 0.9;
  }
  .dotp {
    fill: var(--accent);
    opacity: 0.8;
  }
  .arrow {
    fill: var(--accent);
    opacity: 0.85;
  }
  .klabel {
    width: 180px;
    flex: none;
    font-size: 0.9em;
  }
  .rsz {
    position: absolute;
    left: 0;
    right: 0;
    bottom: -3px;
    height: 8px;
    cursor: ns-resize;
    pointer-events: auto;
  }
  .rsz::after {
    content: "";
    position: absolute;
    left: calc(50% - 18px);
    bottom: 1px;
    width: 36px;
    height: 3px;
    border-radius: 2px;
    background: var(--border);
  }
  .rsz:hover::after { background: var(--text-faint); }
  .node {
    position: absolute;
    touch-action: none;
    background: var(--bg-elev);
    border: 1.5px solid var(--border);
    border-radius: 10px;
    cursor: grab;
    user-select: none;
    box-shadow: 0 4px 14px rgba(0, 0, 0, 0.18);
  }
  .node.sel {
    border-color: var(--accent);
  }
  .node:active {
    cursor: grabbing;
  }
  .nhead {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 8px;
    border-bottom: 1px solid var(--border-soft);
    font-size: 0.8em;
    color: var(--text-dim);
  }
  .nnum {
    width: 18px;
    height: 18px;
    border-radius: 50%;
    background: var(--accent);
    color: var(--accent-contrast);
    font-size: 0.72em;
    font-weight: 700;
    display: flex;
    align-items: center;
    justify-content: center;
    flex: none;
  }
  .nicon {
    font-size: 0.9em;
  }
  .ntype {
    font-weight: 600;
  }
  .node .spacer {
    flex: 1;
  }
  .ghost-xs {
    color: var(--text-faint);
    font-size: 0.9em;
    padding: 0 2px;
  }
  .ghost-xs:hover {
    color: var(--danger);
  }
  .nbody {
    padding: 7px 10px;
    font-size: 0.84em;
    color: var(--text);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    min-height: 28px;
  }
  .note-edit {
    width: 100%;
    background: transparent;
    border: none;
    color: var(--text-dim);
    font-size: 0.9em;
    line-height: 1.45;
    resize: vertical;
    min-height: 54px;
    padding: 0;
    white-space: pre-wrap;
  }
  .note-edit:focus {
    outline: none;
    color: var(--text);
  }
  .balloon-line {
    color: var(--text);
    font-weight: 600;
  }
  .env-row {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }
  .env-k {
    color: var(--accent);
    font-family: var(--mono);
    font-size: 0.9em;
    flex: none;
    max-width: 90px;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .env-input {
    flex: 1;
    min-width: 0;
    padding: 1px 6px;
    font-size: 0.9em;
    font-family: var(--mono);
    height: 22px;
  }
  .env-add {
    color: var(--text-faint);
    font-size: 0.82em;
    padding: 1px 0;
  }
  .env-add:hover {
    color: var(--accent);
  }
  .env-lines {
    white-space: normal;
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-height: 0;
  }
  .env-line {
    font-family: var(--mono);
    font-size: 0.9em;
    color: var(--text-dim);
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .env-line.dim2 {
    color: var(--text-faint);
  }
  .port-in,
  .port-out {
    position: absolute;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    background: var(--bg-panel);
    border: 2px solid var(--accent);
    left: calc(50% - 6px);
    z-index: 2;
  }
  .port-in {
    top: -7px; /* 上方输入口：连线终点落在节点顶部中点 */
  }
  .port-out {
    bottom: -7px; /* 下方输出口：连线起点在节点底部中点 */
    cursor: crosshair;
  }
  .port-out:hover {
    background: var(--accent);
  }
  .runlist {
    display: flex;
    flex-direction: column;
    gap: 6px;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
    margin-right: -6px; /* 给滚动条留位置，不挤压记录宽度 */
    padding-right: 6px;
  }
  .run {
    border: 1px solid var(--border-soft);
    border-radius: 8px;
    overflow: hidden;
    flex-shrink: 0; /* overflow:hidden 的 flex 项最小高度为 0，不禁止收缩会被压扁 */
  }
  .rhead {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    padding: 7px 12px;
  }
  .rhead:hover {
    background: var(--bg-elev);
  }
  .rtime {
    color: var(--text-faint);
    font-size: 0.85em;
  }
  .rlog {
    font-family: var(--mono);
    font-size: 0.78em;
    background: var(--code-bg);
    border-top: 1px solid var(--border-soft);
    padding: 10px 12px;
    max-height: 240px;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-all;
    user-select: text;
    margin: 0;
  }
  .none {
    color: var(--text-faint);
    font-size: 0.88em;
  }
  .col,
  .body {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 0.88em;
  }
  .field label {
    color: var(--text-dim);
  }
  .field.grow {
    flex: 1;
    min-width: 160px;
  }
  .srow {
    display: flex;
    gap: 10px;
    align-items: end;
    flex-wrap: wrap;
  }
  .mono {
    font-family: var(--mono);
    font-size: 0.9em;
  }
  .kv {
    display: flex;
    gap: 6px;
    align-items: center;
    font-size: 0.88em;
    min-width: 0;
  }
  .kv input,
  .kv code,
  .kv span {
    min-width: 0;
  }
  .kv.add input.kn {
    width: 130px;
    flex: none;
  }
  .kv.add input {
    flex: 1;
    min-width: 0;
    width: auto;
  }
  .kv.add .btn {
    flex: none;
  }
  .empty {
    color: var(--text-faint);
    display: flex;
    align-items: center;
    justify-content: center;
  }
</style>
