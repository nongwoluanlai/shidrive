import type { AntigravityUsageResult } from "./types";

export interface AgyQuotaBucket {
  id: string;
  label: string;
  window: "5h" | "weekly" | "other";
  /** 0..100 remaining percent if known */
  remainingPct: number | null;
  detail: string;
  description: string;
  resetAt: string;
}

export interface AgyQuotaGroup {
  id: string;
  name: string;
  models: string[];
  description: string;
  buckets: AgyQuotaBucket[];
}

export interface AgyUsageSummary {
  account: string;
  plan: string;
  credits: string;
  description: string;
  groups: AgyQuotaGroup[];
  rawFallback: string;
}

function num(v: unknown): number | null {
  if (typeof v === "number" && Number.isFinite(v)) return v;
  if (typeof v === "string" && v.trim() !== "") {
    const n = Number(v.replace(/%$/, "").trim());
    if (Number.isFinite(n)) return n;
  }
  return null;
}

function str(v: unknown): string {
  return typeof v === "string" ? v.trim() : "";
}

function toPct(v: unknown, mode: "fraction" | "percent" | "auto" = "auto"): number | null {
  const hasPctSign = typeof v === "string" && v.trim().endsWith("%");
  const n = num(v);
  if (n === null) return null;
  if (hasPctSign || mode === "percent") {
    return n >= 0 && n <= 100 ? Math.round(n) : null;
  }
  if (mode === "fraction") {
    if (n >= 0 && n <= 1) return Math.round(n * 100);
    return n >= 0 && n <= 100 ? Math.round(n) : null;
  }
  // auto: treat fractional decimals (0 < n < 1) as ratios, integers 0..100 as percentages
  if (n > 0 && n < 1) return Math.round(n * 100);
  if (n >= 0 && n <= 100) return Math.round(n);
  return null;
}

function detectWindow(windowRaw: string, nameRaw: string, idRaw: string): "5h" | "weekly" | "other" {
  const s = `${windowRaw} ${nameRaw} ${idRaw}`.toLowerCase();
  if (s.includes("5h") || s.includes("five hour") || s.includes("5-hour") || s.includes("5 hour")) return "5h";
  if (s.includes("week")) return "weekly";
  return "other";
}

function parseGroupModels(desc: string): string[] {
  if (!desc) return [];
  const m = desc.match(/models?\s+within\s+this\s+group\s*:\s*(.+)$/i);
  const body = (m ? m[1] : "").trim();
  if (!body) return [];
  return body
    .split(/[,，]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function parseBucket(item: Record<string, unknown>, fallbackName = "", idx = 0): AgyQuotaBucket | null {
  const nameRaw =
    str(item.label) ||
    str(item.displayName) ||
    str(item.display_name) ||
    str(item.modelName) ||
    str(item.model) ||
    str(item.name) ||
    str(item.id) ||
    fallbackName;
  if (!nameRaw) return null;

  const id = str(item.id) || `${nameRaw}-${idx}`;
  const window = detectWindow(str(item.window), nameRaw, id);

  const usedPct =
    toPct(item.usedFraction, "fraction") ??
    toPct(item.used_fraction, "fraction") ??
    toPct(item.usedPercent, "percent") ??
    toPct(item.used_percent, "percent");
  const rem =
    toPct(item.remainingFraction, "fraction") ??
    toPct(item.remaining_fraction, "fraction") ??
    toPct(item.remainingPercent, "percent") ??
    toPct(item.remaining_percent, "percent") ??
    toPct(item.remainingPercentage, "percent") ??
    toPct(item.remaining, "auto") ??
    (usedPct !== null ? Math.max(0, 100 - usedPct) : null);

  const resetAt =
    str(item.resetTime) ||
    str(item.reset_time) ||
    str(item.resetAt) ||
    str(item.reset_at) ||
    str(item.resetsAt) ||
    str(item.resets_at) ||
    str(item.nextReset);

  const parts: string[] = [];
  if (rem !== null) parts.push(`${rem}%`);
  const used = num(item.used ?? item.consumed);
  const limit = num(item.limit ?? item.total ?? item.quota);
  if (used !== null && limit !== null && limit > 0) parts.push(`${used} / ${limit}`);
  else if (str(item.status)) parts.push(str(item.status));

  return {
    id,
    label: nameRaw,
    window,
    remainingPct: rem,
    detail: parts.join(" · "),
    description: str(item.description),
    resetAt,
  };
}

function sortBuckets(buckets: AgyQuotaBucket[]): AgyQuotaBucket[] {
  const rank = (w: AgyQuotaBucket["window"]) => (w === "5h" ? 0 : w === "weekly" ? 1 : 2);
  return [...buckets].sort((a, b) => rank(a.window) - rank(b.window));
}

/** Parse tab-separated summary from `response` as fallback when `command.data.groups` is absent. */
function parseTsvResponse(text: string): AgyQuotaGroup[] {
  const byGroup = new Map<string, AgyQuotaBucket[]>();
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || !line.includes("\t")) continue;
    const cols = rawLine.split("\t").map((c) => c.trim());
    if (cols.length < 3) continue;
    const [groupName, bucketName, pctStr, resetAt = ""] = cols;
    if (!groupName || !bucketName) continue;
    const pct = toPct(pctStr, "percent");
    const list = byGroup.get(groupName) ?? [];
    list.push({
      id: `${groupName}-${list.length}`,
      label: bucketName,
      window: detectWindow("", bucketName, ""),
      remainingPct: pct,
      detail: pct !== null ? `${pct}%` : pctStr,
      description: "",
      resetAt,
    });
    byGroup.set(groupName, list);
  }
  const groups: AgyQuotaGroup[] = [];
  let gi = 0;
  for (const [name, buckets] of byGroup) {
    groups.push({ id: `tsv-${gi++}`, name, models: [], description: "", buckets: sortBuckets(buckets) });
  }
  return groups;
}

export function formatAgyUsage(res: AntigravityUsageResult): AgyUsageSummary {
  const out: AgyUsageSummary = {
    account: "",
    plan: "",
    credits: "",
    description: "",
    groups: [],
    rawFallback: res.rawText ?? "",
  };
  const p = res.parsed;
  if (!p || typeof p !== "object") {
    if (res.rawText) out.groups = parseTsvResponse(res.rawText);
    return out;
  }

  const obj = p as Record<string, unknown>;
  const cmdData =
    obj.command && typeof obj.command === "object" && (obj.command as Record<string, unknown>).data && typeof (obj.command as Record<string, unknown>).data === "object"
      ? ((obj.command as Record<string, unknown>).data as Record<string, unknown>)
      : null;
  const metaSrc = cmdData ?? obj;

  out.account =
    str(metaSrc.email) ||
    str(metaSrc.account) ||
    str(obj.email) ||
    str(obj.account) ||
    str((obj.user as Record<string, unknown> | undefined)?.email);
  out.plan =
    str(metaSrc.plan) ||
    str(metaSrc.tier) ||
    str(metaSrc.planName) ||
    str(metaSrc.subscription) ||
    str(obj.plan) ||
    str(obj.tier);
  out.description = str(cmdData?.description) || str(obj.description);

  const cred = metaSrc.credits ?? metaSrc.aiCredits ?? metaSrc.ai_credits ?? metaSrc.balance ?? obj.credits ?? obj.balance;
  if (typeof cred === "number" || typeof cred === "string") {
    out.credits = String(cred);
  } else if (cred && typeof cred === "object") {
    const co = cred as Record<string, unknown>;
    const rem = co.remaining ?? co.available ?? co.balance;
    const tot = co.total ?? co.limit;
    if (rem !== undefined && tot !== undefined) out.credits = `${rem} / ${tot}`;
    else if (rem !== undefined) out.credits = String(rem);
  }

  // 1. Official `agy usage --json`: command.data.groups[].buckets[] (or top-level groups[])
  const rawGroups = Array.isArray(cmdData?.groups)
    ? (cmdData.groups as unknown[])
    : Array.isArray(obj.groups)
      ? (obj.groups as unknown[])
      : null;

  if (rawGroups) {
    rawGroups.forEach((g, gi) => {
      if (!g || typeof g !== "object") return;
      const go = g as Record<string, unknown>;
      const name = str(go.name) || str(go.label) || `Group ${gi + 1}`;
      const desc = str(go.description);
      const rawBuckets = Array.isArray(go.buckets)
        ? (go.buckets as unknown[])
        : Array.isArray(go.quotas)
          ? (go.quotas as unknown[])
          : [];
      const buckets: AgyQuotaBucket[] = [];
      rawBuckets.forEach((b, bi) => {
        if (!b || typeof b !== "object") return;
        const parsed = parseBucket(b as Record<string, unknown>, "", bi);
        if (parsed) buckets.push(parsed);
      });
      if (buckets.length) {
        out.groups.push({
          id: str(go.id) || `grp-${gi}`,
          name,
          models: parseGroupModels(desc),
          description: desc,
          buckets: sortBuckets(buckets),
        });
      }
    });
  }

  // 2. Fallback: TSV lines inside `response` field
  if (!out.groups.length && typeof obj.response === "string" && obj.response.trim()) {
    out.groups = parseTsvResponse(obj.response);
  }

  // 3. Fallback: flat lists (`models`, `quotas`, `modelQuotas`, `buckets`, etc.)
  if (!out.groups.length) {
    const flat: AgyQuotaBucket[] = [];
    const listKeys = ["models", "quotas", "modelQuotas", "model_quotas", "buckets", "items", "entries"];
    let list: unknown[] | null = Array.isArray(p) ? p : null;
    if (!list) {
      for (const k of listKeys) {
        if (Array.isArray(metaSrc[k])) {
          list = metaSrc[k] as unknown[];
          break;
        }
        if (metaSrc[k] && typeof metaSrc[k] === "object") {
          const rec = metaSrc[k] as Record<string, unknown>;
          let i = 0;
          for (const [mk, mv] of Object.entries(rec)) {
            if (mv && typeof mv === "object" && !Array.isArray(mv)) {
              const b = parseBucket(mv as Record<string, unknown>, mk, i++);
              if (b) flat.push(b);
            }
          }
          if (flat.length) break;
        }
      }
    }
    if (list) {
      list.forEach((it, i) => {
        if (it && typeof it === "object" && !Array.isArray(it)) {
          const b = parseBucket(it as Record<string, unknown>, "", i);
          if (b) flat.push(b);
        }
      });
    }
    if (flat.length) {
      out.groups.push({ id: "default", name: "Models", models: [], description: "", buckets: flat });
    }
  }

  return out;
}

export function quotaLevel(pct: number | null): "ok" | "warn" | "danger" | "neutral" {
  if (pct === null) return "neutral";
  if (pct >= 50) return "ok";
  if (pct >= 20) return "warn";
  return "danger";
}

export function formatResetInfo(
  iso: string,
  t: (key: string, vars?: Record<string, string | number>) => string,
): { relative: string; local: string } | null {
  if (!iso) return null;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return { relative: "", local: iso };

  const now = new Date();
  const diffMin = Math.round((d.getTime() - now.getTime()) / 60_000);
  let relative = "";
  if (diffMin <= 0) {
    relative = t("即将刷新");
  } else if (diffMin < 60) {
    relative = t("{m} 分钟后刷新", { m: diffMin });
  } else {
    const hours = Math.floor(diffMin / 60);
    const mins = diffMin % 60;
    if (hours < 24) {
      relative = mins > 0 ? t("{h} 小时 {m} 分钟后刷新", { h: hours, m: mins }) : t("{h} 小时后刷新", { h: hours });
    } else {
      const days = Math.floor(hours / 24);
      const remH = hours % 24;
      relative = remH > 0 ? t("{d} 天 {h} 小时后刷新", { d: days, h: remH }) : t("{d} 天后刷新", { d: days });
    }
  }

  const p2 = (n: number) => String(n).padStart(2, "0");
  const hm = `${p2(d.getHours())}:${p2(d.getMinutes())}`;
  const todayKey = `${now.getFullYear()}-${now.getMonth()}-${now.getDate()}`;
  const tmr = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
  const tmrKey = `${tmr.getFullYear()}-${tmr.getMonth()}-${tmr.getDate()}`;
  const dKey = `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;

  const local =
    dKey === todayKey
      ? `${t("今天")} ${hm}`
      : dKey === tmrKey
        ? `${t("明天")} ${hm}`
        : `${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${hm}`;

  return { relative, local };
}
