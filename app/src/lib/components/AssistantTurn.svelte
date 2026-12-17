<script lang="ts">
  // 助手单轮回复卡片：将同一回合的思考过程、工具调用与中间旁白聚合为一个可折叠的「思考与执行过程」条，
  // 下方呈现干净的最终正文回复与回答结束时间，避免流式阶段来一段打一段的冗长排版。
  import { md, localLinkPath } from "../markdown";
  import { tryOpenChatFileLink } from "../preview-file";
  import type { DisplayItem } from "../state.svelte";
  import { formatDisplayTime, toast, currentProject } from "../state.svelte";
  import type { ToolCallUpdate } from "../types";
  import { api } from "../ipc";
  import { t as tr } from "../i18n";
  import ContextMenu from "./ContextMenu.svelte";
  import type { MenuItem } from "./menu-item";

  let {
    items,
    streaming = false,
    forceOpen = false,
  }: {
    items: DisplayItem[];
    streaming?: boolean;
    forceOpen?: boolean;
  } = $props();

  // 将本回合拆成：错误条目 / 过程步骤（思考 + 工具调用 + 工具之前的中间旁白）/ 最终正文回复
  const split = $derived.by(() => {
    const errors: DisplayItem[] = [];
    const nonErr: DisplayItem[] = [];
    for (const it of items) {
      if (it.kind === "error") errors.push(it);
      else nonErr.push(it);
    }
    // 找到最后一个 thought 或 tools 的位置：其后的连续 assistant 文本构成最终正文回复
    let lastProc = -1;
    for (let i = nonErr.length - 1; i >= 0; i--) {
      if (nonErr[i].kind === "thought" || nonErr[i].kind === "tools") {
        lastProc = i;
        break;
      }
    }
    const process: DisplayItem[] = [];
    const trailingAnswer: DisplayItem[] = [];
    for (let i = 0; i < nonErr.length; i++) {
      const it = nonErr[i];
      if (i <= lastProc) process.push(it);
      else if (it.kind === "assistant") trailingAnswer.push(it);
      else process.push(it);
    }
    const answerText = trailingAnswer.map((a) => a.text).filter(Boolean).join("\n\n");
    const answerStreaming = trailingAnswer.some((a) => !!a.streaming);
    // 完成时间优先取本回合最后一条带 time 的记录
    let time = "";
    for (let i = items.length - 1; i >= 0; i--) {
      if (items[i].time) {
        time = items[i].time!;
        break;
      }
    }
    return { process, answerText, answerStreaming, errors, time };
  });

  // 过程统计与实时状态摘要
  const procStats = $derived.by(() => {
    let thoughtCount = 0;
    let toolCount = 0;
    let liveTools = 0;
    let failedTools = 0;
    let activeLabel = "";
    let lastToolTitle = "";
    let thinkingLive = false;
    for (const step of split.process) {
      if (step.kind === "thought") {
        thoughtCount++;
        if (step.streaming) thinkingLive = true;
      } else if (step.kind === "tools" && step.tools?.length) {
        for (const tc of step.tools) {
          if (tc.toolCallId === "__plan__" || tc.toolCallId.startsWith("__plan__:")) continue;
          toolCount++;
          const label = tc.title || tc.kind || tr("工具调用");
          lastToolTitle = label;
          if (tc.status === "in_progress" || tc.status === "pending") {
            liveTools++;
            activeLabel = label;
          } else if (tc.status === "failed") {
            failedTools++;
          }
        }
      }
    }
    const isLive = streaming && (liveTools > 0 || thinkingLive || (!split.answerText && split.process.length > 0));
    const parts: string[] = [];
    if (thoughtCount > 0) parts.push(tr("{count} 段思考", { count: thoughtCount }));
    if (toolCount > 0) parts.push(tr("{count} 次工具调用", { count: toolCount }));
    if (failedTools > 0) parts.push(tr("{count} 失败", { count: failedTools }));
    const meta = parts.join(" · ");
    let headline = "";
    if (isLive) {
      if (activeLabel) headline = tr("正在执行：{label}", { label: activeLabel });
      else if (thinkingLive) headline = tr("正在思考…");
      else if (lastToolTitle) headline = tr("执行中 · {label}", { label: lastToolTitle });
      else headline = tr("正在处理…");
    } else {
      headline = tr("思考与执行过程");
    }
    return { isLive, headline, meta, thoughtCount, toolCount, failedTools };
  });

  // 过程面板默认折叠，点击展开；Ctrl+F 搜索命中内部条目时自动展开
  let procOpen = $state(false);
  $effect(() => {
    if (forceOpen) procOpen = true;
  });

  let expandedTools = $state<Record<string, boolean>>({});
  const toolStatusClass = (s?: string) =>
    s === "completed" ? "ok" : s === "failed" ? "danger" : s === "in_progress" ? "accent" : "warn";
  const toolStatusText = (s?: string) =>
    tr({ pending: "等待中", in_progress: "执行中", completed: "已完成", failed: "失败" }[s ?? "pending"] ?? s ?? "等待中");
  const toolIcon = (kind?: string) =>
    ({ read: "📖", edit: "✏️", delete: "🗑", move: "📂", search: "🔍", execute: "▶", think: "🤔", fetch: "🌐", plan: "🗺", other: "🔧" }[kind ?? "other"] ?? "🔧");

  function toolDetail(tc: ToolCallUpdate): string {
    const parts: string[] = [];
    if (tc.rawInput !== undefined) parts.push(tr("输入：") + "\n" + JSON.stringify(tc.rawInput, null, 2));
    if (tc.rawOutput !== undefined) {
      const out = typeof tc.rawOutput === "string" ? tc.rawOutput : JSON.stringify(tc.rawOutput, null, 2);
      parts.push(tr("输出：") + "\n" + (out.length > 4000 ? out.slice(0, 4000) + "\n" + tr("…(截断)") : out));
    }
    if (tc.content != null) {
      const content = Array.isArray(tc.content)
        ? tc.content
            .map((block: any) => {
              if (block?.type === "content" && block.content?.type === "text") return block.content.text ?? "";
              if (block?.type === "diff") return `${block.path ?? ""}\n--- old\n${block.oldText ?? ""}\n+++ new\n${block.newText ?? ""}`;
              return JSON.stringify(block, null, 2);
            })
            .join("\n\n")
        : typeof tc.content === "string"
          ? tc.content
          : JSON.stringify(tc.content, null, 2);
      parts.push(tr("输出：") + "\n" + (content.length > 4000 ? content.slice(0, 4000) + "\n" + tr("…(截断)") : content));
    }
    return parts.join("\n\n");
  }

  function planEntries(rawOutput: unknown): { content: string; status: string; priority: string }[] {
    return Array.isArray(rawOutput) ? (rawOutput as any) : [];
  }

  async function openLocation(path: string) {
    try {
      const full = path.match(/^([a-zA-Z]:\\[^:]*|\/.*)$/)?.[1] ?? path;
      await api.fsOpenExplorer(full);
    } catch (e) {
      toast("error", String(e));
    }
  }

  // 最终正文 Markdown 渲染节流（180ms）
  const MD_THROTTLE = 180;
  let answerHtml = $state("");
  let lastMdAt = 0;
  let mdTimer: ReturnType<typeof setTimeout> | null = null;
  $effect(() => {
    const src = split.answerText;
    if (!src) {
      if (mdTimer) {
        clearTimeout(mdTimer);
        mdTimer = null;
      }
      answerHtml = "";
      return;
    }
    if (Date.now() - lastMdAt >= MD_THROTTLE) {
      lastMdAt = Date.now();
      answerHtml = md(src);
    } else {
      if (mdTimer) clearTimeout(mdTimer);
      mdTimer = setTimeout(() => {
        mdTimer = null;
        lastMdAt = Date.now();
        answerHtml = md(src);
      }, MD_THROTTLE);
    }
  });
  // 过程步骤（思考 / 中间说明）Markdown 节流缓存：展开过程面板且流式输出时避免每 token 重解析
  let procHtml = $state<Record<string, string>>({});
  let procMdAt = 0;
  let procMdTimer: ReturnType<typeof setTimeout> | null = null;
  $effect(() => {
    if (!procOpen) return;
    const entries = split.process
      .filter((s) => s.kind === "thought" || (s.kind === "assistant" && s.text.trim()))
      .map((s) => [s.id, s.text] as const);
    const renderAll = () => {
      procMdAt = Date.now();
      const next: Record<string, string> = {};
      for (const [id, text] of entries) next[id] = md(text);
      procHtml = next;
    };
    if (!entries.length) {
      procHtml = {};
      return;
    }
    if (Date.now() - procMdAt >= MD_THROTTLE) {
      renderAll();
    } else {
      if (procMdTimer) clearTimeout(procMdTimer);
      procMdTimer = setTimeout(() => {
        procMdTimer = null;
        renderAll();
      }, MD_THROTTLE);
    }
  });
  $effect(() => () => {
    if (mdTimer) clearTimeout(mdTimer);
    if (procMdTimer) clearTimeout(procMdTimer);
  });

  // 气泡交互（右键菜单 / 双击打开链接）
  let ctxMenu = $state<{ x: number; y: number; items: MenuItem[] } | null>(null);
  function onBubbleClick(e: MouseEvent) {
    if (tryOpenChatFileLink(e.target as Element, e)) return;
    if ((e.target as Element).closest?.("a[href]")) e.preventDefault();
  }
  function onBubbleDblclick(e: MouseEvent) {
    const a = (e.target as Element).closest?.("a[href]");
    const href = a?.getAttribute("href");
    if (!href || !/^https?:\/\//i.test(href)) return;
    e.preventDefault();
    e.stopPropagation();
    void api.fsOpenDefault(href).catch((err) => toast("error", String(err)));
  }
  function onContext(e: MouseEvent, copyText: string) {
    e.preventDefault();
    e.stopPropagation();
    const target = e.target as Element;
    const menuItems: MenuItem[] = [];
    const sel = window.getSelection()?.toString() ?? "";
    const copy = (text: string, message: string) =>
      void api.clipboardWriteText(text).then(() => toast("ok", tr(message))).catch((err) => toast("error", String(err)));
    if (sel) menuItems.push({ label: "⧉ 复制选中", run: () => copy(sel, "已复制选中内容") });
    const file = target.closest<HTMLElement>("[data-path]")?.dataset.path;
    const href = target.closest("a[href]")?.getAttribute("href");
    const rawPath = file ?? (href ? localLinkPath(href) : null);
    if (rawPath) {
      const abs = /^(?:[a-z]:[\\/]|[\\/]{2})/i.test(rawPath)
        ? rawPath.replace(/\//g, "\\")
        : `${(currentProject()?.root_path ?? "").replace(/[\\/]+$/, "")}\\${rawPath.replace(/\//g, "\\").replace(/^\\+/, "")}`;
      menuItems.push(
        { label: "📂 打开所在目录", run: () => void api.fsOpenExplorer(abs).catch((err) => toast("error", String(err))) },
        { label: "🚀 打开文件/目录", run: () => void api.fsOpenDefault(abs).catch((err) => toast("error", String(err))) },
      );
    }
    if (copyText) menuItems.push({ label: "⧉ 复制全文", run: () => copy(copyText, "已复制全文") });
    if (menuItems.length) ctxMenu = { x: e.clientX, y: e.clientY, items: menuItems };
  }

  const timeLabel = $derived(formatDisplayTime(split.time));
</script>

<div class="turn-row">
  <div class="avatar ai">AI</div>
  <div class="turn-col">
    {#if split.process.length > 0}
      <div class="proc-card" class:live={procStats.isLive} class:open={procOpen}>
        <button class="proc-head" type="button" onclick={() => (procOpen = !procOpen)}>
          {#if procStats.isLive}
            <span class="dot accent pulse"></span>
          {:else}
            <span class="proc-check">✓</span>
          {/if}
          <span class="proc-title">{procStats.headline}</span>
          {#if procStats.meta}<span class="proc-meta">{procStats.meta}</span>{/if}
          <span class="proc-chev">{procOpen ? "▾" : "▸"}</span>
        </button>
        {#if procOpen}
          <div class="proc-body">
            {#each split.process as step (step.id)}
              {#if step.kind === "thought"}
                <div class="p-step thought-step">
                  <div class="p-tag">💭 {tr("思考过程")}</div>
                  <div class="p-md content" onclick={onBubbleClick} ondblclick={onBubbleDblclick} oncontextmenu={(e) => onContext(e, step.text)}>
                    {@html procHtml[step.id] ?? ""}
                  </div>
                </div>
              {:else if step.kind === "assistant" && step.text.trim()}
                <div class="p-step note-step">
                  <div class="p-tag">💬 {tr("过程说明")}</div>
                  <div class="p-md content" onclick={onBubbleClick} ondblclick={onBubbleDblclick} oncontextmenu={(e) => onContext(e, step.text)}>
                    {@html procHtml[step.id] ?? ""}
                  </div>
                </div>
              {:else if step.kind === "tools" && step.tools?.length}
                <div class="p-tools">
                  {#each step.tools as tc (tc.toolCallId)}
                    {#if tc.toolCallId === "__plan__" || tc.toolCallId.startsWith("__plan__:")}
                      <div class="tool plan">
                        <div class="thead"><span>🗺 {tr("计划")}</span></div>
                        <ul class="plan-list">
                          {#each planEntries(tc.rawOutput) as entry}
                            <li class={entry.status}>
                              <span class="pmark">{entry.status === "completed" ? "✓" : entry.status === "in_progress" ? "▸" : "○"}</span>
                              {entry.content}
                            </li>
                          {/each}
                        </ul>
                      </div>
                    {:else}
                      <div class="tool">
                        <div
                          class="thead"
                          role="button"
                          tabindex="0"
                          onclick={() => (expandedTools[tc.toolCallId] = !expandedTools[tc.toolCallId])}
                          onkeydown={(e) => e.key === "Enter" && (expandedTools[tc.toolCallId] = !expandedTools[tc.toolCallId])}
                        >
                          <span class="tname">{toolIcon(tc.kind)} {tc.title ?? tc.kind ?? tr("工具调用")}</span>
                          <span class="meta">
                            {#if tc.locations?.length}
                              {#each tc.locations.slice(0, 2) as loc, li (`${loc.path}:${loc.line ?? ""}:${li}`)}
                                <a
                                  href="#"
                                  title={loc.path}
                                  onclick={(e) => {
                                    e.preventDefault();
                                    e.stopPropagation();
                                    void openLocation(loc.path);
                                  }}>📍{loc.path.split(/[\\/]/).pop()}</a
                                >
                              {/each}
                            {/if}
                            <span class="badge {toolStatusClass(tc.status)}">{toolStatusText(tc.status)}</span>
                            <span class="tw">{expandedTools[tc.toolCallId] ? "▾" : "▸"}</span>
                          </span>
                        </div>
                        {#if expandedTools[tc.toolCallId]}
                          <pre class="tdetail">{toolDetail(tc) || tr("（无详情）")}</pre>
                        {/if}
                      </div>
                    {/if}
                  {/each}
                </div>
              {/if}
            {/each}
          </div>
        {/if}
      </div>
    {/if}

    {#if split.answerText}
      <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
      <div
        class="bubble ai-bubble content"
        class:streaming={split.answerStreaming}
        onclick={onBubbleClick}
        ondblclick={onBubbleDblclick}
        oncontextmenu={(e) => onContext(e, split.answerText)}
      >
        {@html answerHtml}
      </div>
    {/if}

    {#each split.errors as err (err.id)}
      <div class="bubble error-bubble" oncontextmenu={(e) => onContext(e, err.text)}>{err.text}</div>
    {/each}

    {#if !streaming && timeLabel}
      <div class="turn-time" title={split.time}>{timeLabel}</div>
    {/if}
  </div>
</div>

{#if ctxMenu}
  <ContextMenu x={ctxMenu.x} y={ctxMenu.y} items={ctxMenu.items} onclose={() => (ctxMenu = null)} />
{/if}

<style>
  .turn-row {
    display: flex;
    gap: 10px;
    padding: 6px 20px;
    align-items: flex-start;
  }
  .avatar {
    width: 28px;
    height: 28px;
    border-radius: 8px;
    display: flex;
    align-items: center;
    justify-content: center;
    font-size: 12px;
    font-weight: 700;
    flex: none;
    margin-top: 2px;
    background: var(--accent);
    color: var(--accent-contrast);
  }
  .turn-col {
    display: flex;
    flex-direction: column;
    gap: 6px;
    max-width: min(82%, 880px);
    min-width: 0;
    flex: 0 1 auto;
  }
  .proc-card {
    border: 1px solid var(--border-soft);
    border-radius: calc(var(--radius) - 2px);
    background: color-mix(in srgb, var(--bg-panel) 72%, var(--bg));
    overflow: hidden;
  }
  .proc-card.live {
    border-color: color-mix(in srgb, var(--accent) 45%, var(--border));
  }
  .proc-head {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 6px 11px;
    font-size: 0.84em;
    color: var(--text-dim);
    text-align: left;
  }
  .proc-head:hover {
    background: var(--bg-elev);
    color: var(--text);
  }
  .proc-check {
    color: var(--ok);
    font-weight: 700;
    font-size: 0.9em;
    flex: none;
  }
  .proc-title {
    font-weight: 500;
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .proc-meta {
    color: var(--text-faint);
    font-size: 0.9em;
    white-space: nowrap;
    flex: none;
  }
  .proc-chev {
    margin-left: auto;
    color: var(--text-faint);
    flex: none;
  }
  .proc-body {
    border-top: 1px solid var(--border-soft);
    padding: 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    max-height: 460px;
    overflow-y: auto;
  }
  .p-step {
    padding: 6px 9px;
    border-radius: 6px;
    border-left: 2px solid var(--border);
    background: color-mix(in srgb, var(--bg-elev) 45%, transparent);
  }
  .thought-step {
    border-left-color: color-mix(in srgb, var(--accent) 55%, var(--border));
  }
  .p-tag {
    font-size: 0.78em;
    color: var(--text-faint);
    margin-bottom: 3px;
  }
  .p-md {
    font-size: 0.86em;
    color: var(--text-dim);
    user-select: text;
  }
  .p-tools {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .tool {
    border: 1px solid var(--border-soft);
    border-radius: 6px;
    background: var(--bg-panel);
    overflow: hidden;
  }
  .thead {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 9px;
    font-size: 0.84em;
    cursor: pointer;
  }
  .thead:hover {
    background: var(--bg-elev);
  }
  .tname {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .meta {
    display: flex;
    align-items: center;
    gap: 6px;
    flex: none;
    font-size: 0.9em;
  }
  .meta a {
    color: var(--accent);
    text-decoration: none;
    font-size: 0.88em;
  }
  .tw {
    color: var(--text-faint);
  }
  .tdetail {
    margin: 0;
    padding: 8px 10px;
    border-top: 1px solid var(--border-soft);
    background: var(--code-bg);
    font-family: var(--mono);
    font-size: 0.78em;
    max-height: 260px;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-word;
    user-select: text;
  }
  .plan-list {
    list-style: none;
    padding: 6px 10px 8px;
    margin: 0;
    font-size: 0.85em;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .plan-list li.completed {
    color: var(--text-faint);
    text-decoration: line-through;
  }
  .pmark {
    margin-right: 5px;
    color: var(--accent);
  }
  .bubble {
    padding: 9px 14px;
    border-radius: var(--radius);
    overflow-wrap: break-word;
    min-width: 0;
  }
  .ai-bubble {
    background: var(--bg-panel);
    border: 1px solid var(--border-soft);
    border-top-left-radius: 4px;
    user-select: text;
  }
  .ai-bubble.streaming::after {
    content: "▍";
    color: var(--accent);
    animation: pulse 1s infinite;
  }
  .error-bubble {
    background: color-mix(in srgb, var(--danger) 14%, transparent);
    border: 1px solid color-mix(in srgb, var(--danger) 40%, transparent);
    color: var(--danger);
    user-select: text;
  }
  .turn-time {
    font-size: 0.76em;
    color: var(--text-dim);
    opacity: 0.78;
    padding-left: 4px;
    font-variant-numeric: tabular-nums;
  }
  .content :global(p) {
    margin: 0.45em 0;
  }
  .content :global(p:first-child) {
    margin-top: 0;
  }
  .content :global(p:last-child) {
    margin-bottom: 0;
  }
  .content :global(pre) {
    background: var(--code-bg);
    border: 1px solid var(--border-soft);
    border-radius: 7px;
    padding: 9px 11px;
    overflow: auto;
    margin: 0.55em 0;
    font-family: var(--mono);
    font-size: 0.88em;
  }
  .content :global(code) {
    font-family: var(--mono);
    font-size: 0.9em;
    background: var(--code-bg);
    padding: 1px 4px;
    border-radius: 4px;
  }
  .content :global(pre code) {
    background: none;
    padding: 0;
  }
  .content :global(ul),
  .content :global(ol) {
    padding-left: 1.5em;
    margin: 0.4em 0;
  }
  .content :global(a),
  .content :global(.md-file) {
    color: var(--accent);
    text-decoration: underline;
    cursor: pointer;
  }
  .content :global(table) {
    border-collapse: collapse;
    margin: 0.5em 0;
    font-size: 0.92em;
  }
  .content :global(th),
  .content :global(td) {
    border: 1px solid var(--border);
    padding: 4px 8px;
  }
  .content :global(blockquote) {
    border-left: 3px solid var(--accent);
    padding-left: 10px;
    color: var(--text-dim);
    margin: 0.45em 0;
  }
</style>
