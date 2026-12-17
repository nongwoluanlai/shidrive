// Wire backend events to global state. Called once from App.svelte on mount.
import { listen } from "@tauri-apps/api/event";
import { app, applySessionUpdate, applyBindingStatus, adoptBinding, capabilityLists, toast, chatKey, gotoSession, refreshWorkflows, pushLocal, finishTurn, formatNowTimestamp } from "./state.svelte";
import type { AgentType, ElicitationRequest, GlobalLogEntry, PermissionRequest, SessionReadyInfo } from "./types";
import { pushGlobalLog } from "./global-log.svelte";
import { forgetWorkflow } from "./components/wf-autosave.svelte";
import { api } from "./ipc";

// ---------- 执行后动作（回合结束后触发；配置存 localStorage，聊天页配置栏可改） ----------
export type AfterActionKind = "sound" | "popup" | "shutdown" | "command";
export interface AfterActionCfg {
  kind: AfterActionKind;
  cmd: string;
  /** 弹窗提醒文案「标题:内容」 */
  msg: string;
}

export const DEFAULT_POPUP_MSG = "任务完成，点我查看~:嘟嘟噜";
/** 旧版默认文案：未自定义过的用户随默认值一起升级 */
const LEGACY_POPUP_MSG = "ShiDrive:嘟嘟噜";
const AFTER_ACTION_KINDS: AfterActionKind[] = ["sound", "popup", "shutdown", "command"];

export function loadAfterAction(): AfterActionCfg {
  try {
    const raw = localStorage.getItem("shidrive.afterAction");
    if (raw) {
      const v = JSON.parse(raw) as Partial<AfterActionCfg>;
      if (v && AFTER_ACTION_KINDS.includes(v.kind as AfterActionKind)) {
        return {
          kind: v.kind as AfterActionKind,
          cmd: typeof v.cmd === "string" ? v.cmd : "",
          msg: typeof v.msg === "string" && v.msg !== LEGACY_POPUP_MSG ? v.msg : DEFAULT_POPUP_MSG,
        };
      }
    }
  } catch {}
  return { kind: "sound", cmd: "", msg: DEFAULT_POPUP_MSG };
}

export function saveAfterAction(cfg: AfterActionCfg) {
  try {
    localStorage.setItem("shidrive.afterAction", JSON.stringify(cfg));
  } catch {}
  app.afterActionRev++;
}

function fireAfterAction(contextId: string, agentType: string) {
  const cfg = loadAfterAction();
  if (cfg.kind === "sound") {
    void api.systemAfterAction("sound", "").catch(() => {});
  } else if (cfg.kind === "popup") {
    void api.systemNotify(cfg.msg.trim() || DEFAULT_POPUP_MSG, contextId, agentType).catch(() => {});
  } else if (cfg.kind === "shutdown") {
    // 触发关机后立即改回默认「声音提示」，避免忘记改回导致下次任务完成再次关机
    saveAfterAction({ ...cfg, kind: "sound" });
    void api.systemAfterAction("shutdown", "").catch(() => {});
    toast("warn", "回合已结束：已安排 30 秒后关机（cmd 执行 shutdown /a 可取消），执行后动作已恢复为默认声音提示");
  } else if (cfg.kind === "command" && cfg.cmd.trim()) {
    void api.systemAfterAction("command", cfg.cmd).catch(() => {});
  }
}

let wiredUnlistens: (() => void)[] = [];

export async function wireEvents() {
  for (const off of wiredUnlistens.splice(0)) {
    try { off(); } catch { /* ignore */ }
  }
  const on = async <T,>(event: string, handler: (e: { payload: T }) => void) => {
    const off = await listen<T>(event, handler);
    wiredUnlistens.push(off);
  };
  await on<{
    agentType: AgentType;
    sessionId?: string;
    contextId?: string | null;
    update?: { sessionUpdate?: string } & Record<string, unknown>;
    turnId?: string;
    connectionId?: string;
    source?: string;
    sessionExpired?: boolean;
    detail?: string;
  }>("acp://update", (e) => {
    const p = e.payload;
    if (p.sessionExpired) {
      toast("warn", `会话已失效（${p.agentType}）${p.detail ? "：" + p.detail : ""}，请新建会话`);
      return;
    }
    if (p.update && p.source !== "workflow") {
      const ctxId = p.contextId ?? findContextBySession(p.agentType, p.sessionId);
      // 找不到所属上下文的更新以前会写进 "-:agent" 这个没有任何界面展示、也永远
      // 不会被清理的幽灵聊天里（只增不减）；现在直接丢弃
      if (!ctxId) return;
      applySessionUpdate(p.agentType, ctxId, p.sessionId ?? "", p.update, p);
    }
  });

  // 网站接入：网页端发出的提问同步显示到桌面聊天（回合状态由 binding-status 事件驱动）
  await on<{ contextId: string; agentType: string; text: string; origin: string; time?: string }>("chat://prompt", (e) => {
    const p = e.payload;
    if (p?.origin !== "web" || !p.contextId) return;
    const key = chatKey(p.contextId, p.agentType);
    if (!app.chat[key] || !app.bindingSession[key]) return;
    pushLocal(key, { kind: "user", text: p.text, time: p.time || formatNowTimestamp() });
  });

  await on<{ agentType: AgentType; state: string }>("acp://status", (e) => {
    app.agentStatus[e.payload.agentType] = e.payload.state;
    // 适配器断开或重启：立即清理该 agent 残留的前端运行态，避免出现幽灵“运行中”
    if (e.payload.state === "disconnected") {
      const suffix = `:${e.payload.agentType}`;
      for (const k of new Set([...Object.keys(app.streaming), ...Object.keys(app.activeTurn)])) {
        if (!k.endsWith(suffix)) continue;
        if (app.streaming[k] || app.activeTurn[k]) {
          const ctxId = k.slice(0, -suffix.length);
          finishTurn(e.payload.agentType, ctxId === "-" ? null : ctxId);
        }
      }
    }
  });

  await on<PermissionRequest>("acp://permission", (e) => {
    app.permissions.push(e.payload);
  });

  await on<ElicitationRequest>("acp://elicitation", (e) => {
    app.elicitations.push(e.payload);
  });

  await on<{ requestIds: string[] }>("acp://requests-cancelled", (e) => {
    const ids = new Set(e.payload.requestIds);
    app.permissions = app.permissions.filter((r) => !ids.has(r.requestId));
    app.elicitations = app.elicitations.filter((r) => !ids.has(r.requestId));
  });

  await on<{ agentType: AgentType }>("acp://caps-invalidated", (e) => {
    delete app.agentCaps[e.payload.agentType];
  });

  await on<SessionReadyInfo>("acp://session-ready", (e) => {
    const p = e.payload;
    const key = chatKey(p.contextId, p.agentType);
    const old = app.sessionInfo[key];
    const prev = old?.sessionId === p.sessionId && old.connectionId === p.connectionId ? old : undefined;
    adoptBinding(key, p.sessionId);
    const merged: SessionReadyInfo = { ...p, response: { ...prev?.response, ...p.response } };
    const storedCaps = app.agentCaps[p.agentType];
    // 适配器版本升级后自动失效旧缓存，避免旧版模型/配置项引发 -32602
    const versionMatches =
      !p.adapterVersion || !storedCaps?._adapterVersion || storedCaps._adapterVersion === p.adapterVersion;
    const cached = versionMatches ? capabilityLists(storedCaps ?? {}) : {};
    if (!merged.response.models && cached.models) merged.response.models = cached.models;
    if (!merged.response.configOptions?.length && cached.configOptions) merged.response.configOptions = cached.configOptions;
    app.sessionInfo[key] = merged;
    if (p.title != null) app.bindingTitleMap[key] = p.title;
    const caps = merged.response;
    if (caps.models || caps.configOptions) {
      const nextCaps = { ...capabilityLists(caps), ...(p.adapterVersion ? { _adapterVersion: p.adapterVersion } : {}) };
      app.agentCaps[p.agentType] = nextCaps;
      void api.settingsSet("caps." + p.agentType, JSON.stringify(nextCaps)).catch(() => {});
    }
    // Pre-session choices belong to a context+agent, not to whichever session
    // happens to become ready first on this adapter.
    const pending = app.pendingCfg[key];
    if (pending) {
      delete app.pendingCfg[key];
      for (const [id, value] of Object.entries(pending)) {
        void api.acpSetConfigOption(p.contextId, p.agentType, id, value, p.sessionId).catch(() => {});
      }
    }
  });

  await on<{
    contextId: string; agentType: string; status: string; sessionId: string;
    turnId: string; connectionId?: string; source?: string; reconciled?: boolean; backgroundSubagents?: number;
  }>("acp://binding-status", (e) => {
    if (applyBindingStatus(e.payload)) {
      app.treeRev++;
      fireAfterAction(e.payload.contextId, e.payload.agentType);
    }
  });

  // Workflow output is displayed in its run log; only refresh the file tree here.
  await on<{ status: string }>("acp://workflow-status", (e) => {
    if (e.payload.status === "completed" || e.payload.status === "interrupted") app.treeRev++;
  });

  // workflow run log/status: global so the 运行中 view keeps state across tab switches
  await on<{ runId: string; line: string }>("wf://log", (e) => {
    const { runId, line } = e.payload;
    const logs = app.wfLiveLogs;
    const next = (logs[runId] ?? "") + line + "\n";
    logs[runId] = next.length > 400_000 ? next.slice(next.length - 300_000) : next;
    // keep memory bounded: keep only the 20 most recent run logs
    const keys = Object.keys(logs);
    if (keys.length > 20) {
      for (const k of keys.slice(0, keys.length - 20)) {
        if (!Object.values(app.wfRunning).includes(k)) delete logs[k];
      }
    }
  });

  // 弹窗提醒被点击：后端已唤出主窗口，这里切到对应项目 / 上下文 / Agent 会话
  await on<{ contextId: string; agentType: string; projectId?: string | null }>("notify://clicked", (e) => {
    const p = e.payload;
    void gotoSession(p.projectId ?? null, p.contextId, p.agentType as AgentType);
  });

  // 单次定时工作流「执行后销毁」：引擎已删除，刷新列表并清掉选中/草稿
  await on<{ workflowId: string; projectId: string; name: string }>("wf://deleted", (e) => {
    const { workflowId, projectId, name } = e.payload;
    delete app.wfRunning[workflowId];
    if (app.workflowSelected === workflowId) app.workflowSelected = null;
    forgetWorkflow(workflowId);
    if (app.projectId === projectId) void refreshWorkflows();
    toast("info", `单次工作流「${name}」已执行完成并按设置自动删除`);
  });

  // MCP 创建/修改/删除工作流：实时同步侧边栏与工作流视图，无需手动切项目刷新
  await on<{ projectId: string; workflowId: string; action: string }>("wf://changed", (e) => {
    const { projectId, workflowId, action } = e.payload;
    if (action === "deleted") {
      delete app.wfRunning[workflowId];
      if (app.workflowSelected === workflowId) app.workflowSelected = null;
      forgetWorkflow(workflowId);
    }
    if (app.projectId === projectId) void refreshWorkflows();
  });

  await on<GlobalLogEntry>("glog://entry", (e) => {
    pushGlobalLog(e.payload);
  });

  await on<{ runId: string; workflowId: string; status: string }>("wf://status", (e) => {
    const { runId, workflowId, status } = e.payload;
    if (status === "running") {
      app.wfRunning[workflowId] = runId;
      if (!app.wfLiveLogs[runId]) app.wfLiveLogs[runId] = "";
    } else {
      delete app.wfRunning[workflowId];
    }
  });
}

function findContextBySession(agentType: AgentType, sessionId?: string): string | null {
  if (!sessionId) return null;
  for (const [key, bound] of Object.entries(app.bindingSession)) {
    if (key.endsWith(`:${agentType}`) && bound === sessionId) {
      return key.slice(0, key.length - agentType.length - 1);
    }
  }
  return null;
}
