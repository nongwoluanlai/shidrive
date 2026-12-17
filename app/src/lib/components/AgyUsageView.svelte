<script lang="ts">
  import { formatAgyUsage, formatResetInfo, quotaLevel, type AgyQuotaBucket } from "../agy-usage";
  import { t } from "../i18n";
  import type { AntigravityUsageResult } from "../types";

  let {
    data,
    compact = false,
    onLogin,
  }: {
    data: AntigravityUsageResult;
    compact?: boolean;
    onLogin?: () => void;
  } = $props();

  let showRaw = $state(false);
  let showNote = $state(false);

  const summary = $derived(formatAgyUsage(data));
  const prettyRaw = $derived.by(() => {
    if (data.parsed && typeof data.parsed === "object") {
      try {
        return JSON.stringify(data.parsed, null, 2);
      } catch {
        // fall through
      }
    }
    return summary.rawFallback;
  });

  function windowLabel(b: AgyQuotaBucket): string {
    if (b.window === "5h") return t("5 小时限额");
    if (b.window === "weekly") return t("每周限额");
    return b.label;
  }

  function groupDisplayName(name: string): string {
    const low = name.trim().toLowerCase();
    if (low === "gemini models") return t("Gemini 模型组");
    if (low === "claude and gpt models") return t("Claude / GPT 模型组");
    return name;
  }
</script>

<div class="agy-view" class:compact>
  {#if summary.account || summary.plan || summary.credits}
    <div class="agy-meta">
      {#if summary.account}<span class="badge">{summary.account}</span>{/if}
      {#if summary.plan}<span class="badge accent">{summary.plan}</span>{/if}
      {#if summary.credits}<span class="badge ok">{t("额度：{v}", { v: summary.credits })}</span>{/if}
    </div>
  {/if}

  {#if data.needLogin}
    <div class="agy-login-box">
      <div class="agy-warn">{t("尚未登录 Antigravity：请先完成账号登录再查询配额。")}</div>
      {#if onLogin}
        <button class="btn sm primary" onclick={onLogin}>🔑 {t("登录 Antigravity")}</button>
      {/if}
    </div>
  {:else if summary.groups.length}
    <div class="agy-groups">
      {#each summary.groups as grp (grp.id)}
        <div class="agy-group">
          <div class="agy-grp-head">
            <span class="agy-grp-title">{groupDisplayName(grp.name)}</span>
            {#if grp.models.length && compact}
              <span class="agy-grp-count" title={grp.models.join(" · ")}>{t("{n} 个模型", { n: grp.models.length })}</span>
            {/if}
          </div>
          {#if grp.models.length && !compact}
            <div class="agy-models" title={grp.models.join(", ")}>
              {#each grp.models as m, mi (`${m}:${mi}`)}
                <span class="agy-model-chip">{m}</span>
              {/each}
            </div>
          {/if}

          <div class="agy-buckets">
            {#each grp.buckets as b, bi (`${b.id}:${bi}`)}
              {@const lvl = quotaLevel(b.remainingPct)}
              {@const reset = formatResetInfo(b.resetAt, t)}
              <div class="agy-bucket" title={b.description || b.label}>
                <div class="agy-b-top">
                  <span class="agy-b-label">
                    <span class="agy-win-dot {b.window}"></span>
                    {windowLabel(b)}
                  </span>
                  <span class="agy-b-pct mono {lvl}">
                    {b.remainingPct !== null ? `${b.remainingPct}%` : (b.detail || "—")}
                  </span>
                </div>
                {#if b.remainingPct !== null}
                  <div class="agy-bar">
                    <div class="agy-fill {lvl}" style="width: {Math.max(0, Math.min(100, b.remainingPct))}%"></div>
                  </div>
                {/if}
                <div class="agy-b-sub">
                  {#if reset}
                    <span class="agy-reset-rel">{reset.relative || reset.local}</span>
                    {#if reset.relative && reset.local}
                      <span class="agy-reset-at mono">{reset.local}</span>
                    {/if}
                  {:else if b.remainingPct === 100}
                    <span class="agy-reset-full">{t("当前满额")}</span>
                  {:else if b.description}
                    <span class="agy-reset-rel">{b.description}</span>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        </div>
      {/each}
    </div>
  {:else if summary.rawFallback}
    <pre class="agy-raw mono">{summary.rawFallback}</pre>
  {:else}
    <div class="agy-empty">{t("未返回配额详情")}</div>
  {/if}

  {#if showNote && summary.description}
    <div class="agy-note">{summary.description}</div>
  {/if}
  {#if showRaw && prettyRaw}
    <pre class="agy-raw mono">{prettyRaw}</pre>
  {/if}

  <div class="agy-foot">
    <div class="agy-foot-tools">
      {#if summary.description}
        <button class="agy-link" onclick={() => (showNote = !showNote)}>
          {showNote ? t("收起说明") : t("配额说明")}
        </button>
      {/if}
      {#if prettyRaw && summary.groups.length}
        <button class="agy-link" onclick={() => (showRaw = !showRaw)}>
          {showRaw ? t("隐藏原始数据") : t("原始 JSON")}
        </button>
      {/if}
    </div>
    <span class="agy-stamp mono">
      {data.fetchedAt}{#if data.wrapperUsed} · proxy{/if}
    </span>
  </div>
</div>

<style>
  .agy-view {
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }
  .agy-view.compact {
    gap: 6px;
  }
  .agy-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }
  .agy-login-box {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 8px;
  }
  .agy-warn {
    color: var(--warn);
    font-size: 0.84em;
    line-height: 1.45;
  }
  .agy-groups {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(230px, 1fr));
    gap: 8px;
    min-width: 0;
  }
  .agy-view.compact .agy-groups {
    grid-template-columns: minmax(0, 1fr);
    gap: 6px;
  }
  .agy-group {
    background: var(--bg-elev);
    border: 1px solid var(--border-soft);
    border-radius: 8px;
    padding: 9px 11px;
    display: flex;
    flex-direction: column;
    gap: 7px;
    min-width: 0;
    overflow: hidden;
  }
  .agy-view.compact .agy-group {
    padding: 7px 9px;
    gap: 5px;
  }
  .agy-grp-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-width: 0;
  }
  .agy-grp-title {
    font-weight: 600;
    font-size: 0.86em;
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .agy-view.compact .agy-grp-title {
    font-size: 0.82em;
  }
  .agy-grp-count {
    font-size: 0.72em;
    color: var(--text-faint);
    white-space: nowrap;
    cursor: help;
  }
  .agy-models {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .agy-model-chip {
    font-size: 0.72em;
    line-height: 1.3;
    padding: 1px 6px;
    border-radius: 999px;
    background: color-mix(in srgb, var(--bg-elev2) 85%, transparent);
    border: 1px solid var(--border-soft);
    color: var(--text-dim);
  }
  .agy-buckets {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
  }
  .agy-view.compact .agy-buckets {
    gap: 5px;
  }
  .agy-bucket {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  .agy-b-top {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 8px;
  }
  .agy-b-label {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 0.78em;
    color: var(--text-dim);
  }
  .agy-win-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent);
    flex: none;
  }
  .agy-win-dot.weekly {
    background: color-mix(in srgb, var(--accent) 65%, var(--text-dim));
  }
  .agy-b-pct {
    font-weight: 700;
    font-size: 0.88em;
    font-variant-numeric: tabular-nums;
  }
  .agy-b-pct.ok { color: var(--ok); }
  .agy-b-pct.warn { color: var(--warn); }
  .agy-b-pct.danger { color: var(--danger); }
  .agy-b-pct.neutral { color: var(--text); }
  .agy-bar {
    height: 6px;
    border-radius: 999px;
    background: var(--bg-elev2);
    overflow: hidden;
  }
  .agy-view.compact .agy-bar {
    height: 5px;
  }
  .agy-fill {
    height: 100%;
    border-radius: 999px;
    transition: width 0.25s ease;
  }
  .agy-fill.ok { background: var(--ok); }
  .agy-fill.warn { background: var(--warn); }
  .agy-fill.danger { background: var(--danger); }
  .agy-fill.neutral { background: var(--accent); }
  .agy-b-sub {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: 0.74em;
    color: var(--text-faint);
  }
  .agy-reset-rel {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .agy-reset-at {
    white-space: nowrap;
    opacity: 0.85;
  }
  .agy-reset-full {
    color: var(--ok);
    opacity: 0.9;
  }
  .agy-note {
    font-size: 0.76em;
    line-height: 1.5;
    color: var(--text-dim);
    background: var(--bg-elev);
    border: 1px solid var(--border-soft);
    border-radius: 6px;
    padding: 7px 9px;
    user-select: text;
  }
  .agy-raw {
    margin: 0;
    padding: 7px 9px;
    background: var(--code-bg);
    border: 1px solid var(--border-soft);
    border-radius: 6px;
    font-size: 0.74em;
    max-height: 180px;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-word;
    color: var(--text-dim);
    user-select: text;
  }
  .agy-empty {
    color: var(--text-faint);
    font-size: 0.82em;
  }
  .agy-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: 0.74em;
    color: var(--text-faint);
    padding-top: 2px;
  }
  .agy-foot-tools {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .agy-link {
    color: var(--text-faint);
    font-size: 1em;
    padding: 0;
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .agy-link:hover {
    color: var(--accent);
  }
  .agy-stamp {
    white-space: nowrap;
    opacity: 0.85;
  }
</style>
