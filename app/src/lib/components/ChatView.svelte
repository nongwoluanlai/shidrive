<script lang="ts">
  import Icon from "./Icon.svelte";
  import { tick, untrack } from "svelte";
  import { prepareImage, MAX_IMAGES } from "../images";
  import { app, chatKey, currentContext, finishTurn, setChatRows, pushLocal, toast, clearChat, sharedContextPrompt, switchAgent, loadChatLocal, saveCfgPref, clearCfgPref, fullAccessDefault, touchChat, nextId, adoptBinding, invalidateBindingRead, addDraftImage, clearDraftImages, formatNowTimestamp } from "../state.svelte";
import { confirmDialog, promptDialog } from "../dialog.svelte";
  import { api } from "../ipc";
  import { emitSkinEvent } from "../skin-fx/bus";
  import MessageItem from "./MessageItem.svelte";
  import AssistantTurn from "./AssistantTurn.svelte";
  import { t } from "../i18n";
  import ContextMenu from "./ContextMenu.svelte";
  import ChatTimeline from "./ChatTimeline.svelte";
  import { addScheduledSend, cancelScheduledSend, fmtAt, scheduledFor, sendScheduledNow } from "../scheduled-send.svelte";
  import { loadAfterAction, saveAfterAction as persistAfterAction, DEFAULT_POPUP_MSG, type AfterActionCfg, type AfterActionKind } from "../events";
  import AgyUsageView from "./AgyUsageView.svelte";
  import type { AgentType, AntigravityUsageResult, Context, SessionReadyInfo } from "../types";
import type { DisplayItem } from "../state.svelte";

  let agyQuotaOpen = $state(false);
  let agyQuotaBusy = $state(false);
  let agyQuotaData = $state<AntigravityUsageResult | null>(null);

  async function refreshAgyQuota() {
    agyQuotaBusy = true;
    try {
      agyQuotaData = await api.acpAntigravityUsage();
    } catch (e) {
      toast("error", String(e));
    } finally {
      agyQuotaBusy = false;
    }
  }

  function toggleAgyQuota() {
    agyQuotaOpen = !agyQuotaOpen;
    if (agyQuotaOpen && !agyQuotaData && !agyQuotaBusy) {
      void refreshAgyQuota();
    }
  }

  $effect(() => {
    if (app.agent !== "antigravity") agyQuotaOpen = false;
  });

  let input = $state("");
  let listEl: HTMLDivElement | undefined = $state();
  let msgsInnerEl: HTMLDivElement | undefined = $state();
  let stickToBottom = $state(true);

  const ctx = $derived(currentContext());
  // 会话身份：上下文 + 适配器。
  // 注：此前「切 agent 后 key 不变」的现象并非 $derived 失效，而是切换那一帧
  // 滑窗索引仍停留在旧会话（startIdx>0），topPad 遍历新 items 越界抛错中断了渲染。
  const key = $derived(chatKey(ctx?.id ?? null, app.agent));
  /** Attachments share the text draft identity. */
  const pendingImages = $derived(app.draftImages[key] ?? []);
  // 按会话记录“正在发送”，而不是整个组件一个开关：某个会话的回合进行中不应锁住其他会话。
  const sending = $derived(app.streaming[key] ?? false);
  const items = $derived(app.chat[key] ?? []);
  // 将连续的非 user 条目按回合聚合成单个助手回复块（思考 + 工具调用折叠在过程条内，正文在下方），
  // 避免流式期间“来一段打一段、最后才合并”导致的冗长排版。
  type ChatBlock =
    | { kind: "user"; id: string; item: DisplayItem }
    | { kind: "turn"; id: string; items: DisplayItem[] };
  const blocks = $derived.by<ChatBlock[]>(() => {
    const out: ChatBlock[] = [];
    for (const it of items) {
      if (it.kind === "user") {
        out.push({ kind: "user", id: it.id, item: it });
      } else {
        const last = out[out.length - 1];
        if (last && last.kind === "turn") last.items.push(it);
        else out.push({ kind: "turn", id: it.id, items: [it] });
      }
    }
    return out;
  });
  // 搜索跳转命中过程内部条目时自动展开该回合的过程面板
  let forceOpenTurns = $state<Record<string, boolean>>({});
  // ============ 有界滑窗渲染：内存/卡顿与定位能力兼得 ============
  // 设计：消息数据全量在内存（供搜索/时间轴索引），DOM 只渲染 [startIdx, endIdx)
  // 窗口（最多 MAX_RENDER 条）。窗口外的消息用「高度缓存 + 估算」占位，保持滚动条
  // 比例；所有定位（搜索跳转/时间轴/↑键）都通过 scrollToItem 原语：先把目标纳入
  // 窗口，再精准滚动。DOM 有界 → 长会话不再卡顿；索引全量 → 定位不丢。
  const CHUNK = 30;
  const MAX_RENDER = 180;
  let startIdx = $state(0);
  let endIdx = $state(0);
  // 会话切换时在渲染「之前」同步复位滑窗：旧会话的 startIdx/endIdx 不能带到新 blocks 上
  let windowKey = "";
  $effect.pre(() => {
    const k = key;
    if (k === windowKey) return;
    windowKey = k;
    untrack(() => {
      const n = blocks.length;
      endIdx = Math.min(n, CHUNK);
      startIdx = 0;
      if (n > CHUNK) { endIdx = n; startIdx = Math.max(0, n - CHUNK); }
      forceOpenTurns = {};
    });
  });
  const shownBlocks = $derived(blocks.slice(startIdx, endIdx));
  const olderCount = $derived(startIdx);
  const newerHidden = $derived(Math.max(0, blocks.length - endIdx));

  // 高度缓存：渲染过的回合块记实测高度，未渲染的按类型/长度估算
  const hMap = new Map<string, number>();
  let hVersion = $state(0);
  function estHeight(b: ChatBlock): number {
    if (b.kind === "user") return Math.min(84 + Math.round((b.item.text?.length ?? 0) * 0.28), 2600);
    let h = 76;
    let hasProc = false;
    let ansChars = 0;
    for (const it of b.items) {
      if (it.kind === "tools" || it.kind === "thought") hasProc = true;
      else if (it.kind === "assistant") ansChars += it.text?.length ?? 0;
      else if (it.kind === "error") h += 64;
    }
    if (hasProc) h += 44;
    return Math.min(h + Math.round(ansChars * 0.28), 2600);
  }
  function hOf(b: ChatBlock | undefined): number {
    void hVersion;
    if (!b) return 0; // 防御：索引越界不应中断渲染
    return hMap.get(b.id) ?? estHeight(b);
  }
  const chatRevNum = () => app.chatRev[key] ?? 0;
  const padCache = { key: "", rev: -1, start: -1, end: -1, hV: -1, len: -1, top: 0, bot: 0 };
  const topPad = $derived.by(() => {
    const rev = chatRevNum();
    if (padCache.key !== key || padCache.rev !== rev) {
      hMap.clear();
      padCache.key = key; padCache.rev = rev; padCache.start = -1; padCache.end = -1; padCache.len = -1;
    }
    if (padCache.hV !== hVersion) {
      padCache.hV = hVersion; padCache.start = -1; padCache.end = -1;
    }
    if (padCache.start < 0 || padCache.start > startIdx) {
      let sum = 0;
      const lim = Math.min(startIdx, blocks.length);
      for (let i = 0; i < lim; i++) sum += hOf(blocks[i]);
      padCache.top = sum; padCache.start = startIdx;
    } else if (padCache.start < startIdx) {
      const lim = Math.min(startIdx, blocks.length);
      for (let i = padCache.start; i < lim; i++) padCache.top += hOf(blocks[i]);
      padCache.start = startIdx;
    }
    return Math.max(0, padCache.top);
  });
  const botPad = $derived.by(() => {
    topPad;
    if (padCache.end < 0 || padCache.end > endIdx || padCache.len > blocks.length) {
      let sum = 0;
      for (let i = endIdx; i < blocks.length; i++) sum += hOf(blocks[i]);
      padCache.bot = sum; padCache.end = endIdx; padCache.len = blocks.length;
    } else {
      if (padCache.end < endIdx) {
        for (let i = padCache.end; i < endIdx; i++) padCache.bot -= hOf(blocks[i]);
        padCache.end = endIdx;
      }
      if (padCache.len < blocks.length) {
        for (let i = padCache.len; i < blocks.length; i++) padCache.bot += hOf(blocks[i]);
        padCache.len = blocks.length;
      }
    }
    return Math.max(0, padCache.bot);
  });

  // 记录当前已渲染消息的实测高度（滚动/开窗后惰性调用）。
  // 缩放防护：rAF 合并多次请求；视口宽度未变时跳过（高度自然变化不重测，
  // 贴底由 ResizeObserver 负责）——否则拖拽缩放时每帧 240 次 getBoundingClientRect
  // 强制回流 + 占位高度重算 + 再触发布局，形成正反馈把主线程打满。
  let measureScheduled = false;
  let lastMeasureWidth = -1;
  function measureRendered(force = false) {
    if (!listEl) return;
    if (force) { doMeasure(); return; }
    if (measureScheduled) return;
    measureScheduled = true;
    requestAnimationFrame(() => {
      measureScheduled = false;
      if (!listEl) return;
      const w = listEl.clientWidth;
      if (w === lastMeasureWidth) return;
      lastMeasureWidth = w;
      doMeasure();
    });
  }
  // content-visibility:auto 下离屏条目被跳过排版，getBoundingClientRect 给出的是
  // contain-intrinsic-size 占位（未渲染过的一律 120px）——记进 hMap 会用 120 覆盖更准的
  // 估算值，占位高度随之失真。只记真正排过版的条目。
  function isSkipped(el: HTMLElement): boolean {
    const cv = (el as HTMLElement & { checkVisibility?: (o: { contentVisibilityAuto: boolean }) => boolean }).checkVisibility;
    return typeof cv === "function" && !cv.call(el, { contentVisibilityAuto: true });
  }
  function doMeasure() {
    if (!listEl) return;
    lastMeasureWidth = listEl.clientWidth;
    const wrappers = listEl.querySelectorAll<HTMLDivElement>('.msgs-inner > div[id^="msg-"]');
    let changed = false;
    for (const el of wrappers) {
      if (isSkipped(el)) continue;
      const id = el.id.slice(4);
      const h = Math.round(el.getBoundingClientRect().height);
      if (h > 0 && hMap.get(id) !== h) { hMap.set(id, h); changed = true; }
    }
    if (changed) hVersion++;
  }

  const idToIndex = $derived.by(() => {
    const m = new Map<string, number>();
    blocks.forEach((b, i) => {
      m.set(b.id, i);
      if (b.kind === "turn") {
        for (const it of b.items) m.set(it.id, i);
      }
    });
    return m;
  });
  const idToBlockId = $derived.by(() => {
    const m = new Map<string, string>();
    for (const b of blocks) {
      m.set(b.id, b.id);
      if (b.kind === "turn") {
        for (const it of b.items) m.set(it.id, b.id);
      }
    }
    return m;
  });

  // 把 index 纳入渲染窗口（以目标为中心开窗，双端不超 MAX_RENDER）
  function ensureRendered(index: number) {
    const len = blocks.length;
    if (index >= startIdx && index < endIdx) return;
    let e = Math.min(len, index + Math.ceil(MAX_RENDER / 2));
    let s = Math.max(0, e - MAX_RENDER);
    if (index < s) s = Math.max(0, index - CHUNK);
    e = Math.min(len, Math.max(e, s + 1));
    if (e - s > MAX_RENDER) s = e - MAX_RENDER;
    startIdx = Math.max(0, s);
    endIdx = Math.max(startIdx + 1, e);
  }

  // ============ 统一定位原语：确保渲染 → 精准滚动 → 闪烁提示 ============
  // 目标与当前视口之间隔着的条目多半处于 content-visibility:auto 的「跳过」态，
  // 它们的盒子只是 120px 占位；按这些占位算出的 scrollTop 落地后，浏览器把新视口
  // 附近的条目真正排版（普遍高于 120px），目标随即被顶出视口——单次校准只能追上
  // 第一波变化，每按一次「上一个」目标就再偏一截（搜索向上跳、看着没动，手动一滚
  // 才出现）。所以改成逐帧收敛：连续两帧不需要修正才算落定，上限 12 帧。
  //
  // 抖动根因：即便逐帧收敛，每一帧仍先把「目标被顶走」的中间状态画出来，再在下一帧拉回——
  // 用户看到的就是定位后上下抖。现在先把目标前后若干条强制真正排版（.cv-settle =
  // content-visibility:visible），等 contain-intrinsic-size:auto 记住它们的真实高度后
  // 再撤掉：它们之后再被跳过也按真实高度占位，落点一次到位，不再逐帧漂移。
  const SETTLE_BEFORE = 12;
  const SETTLE_AFTER = 20;
  function settleAround(idx: number): HTMLElement[] {
    if (!listEl) return [];
    const out: HTMLElement[] = [];
    for (const el of listEl.querySelectorAll<HTMLElement>('.msgs-inner > div[id^="msg-"]')) {
      const i = idToIndex.get(el.id.slice(4));
      if (i === undefined || i < idx - SETTLE_BEFORE || i > idx + SETTLE_AFTER) continue;
      el.classList.add("cv-settle");
      out.push(el);
    }
    return out;
  }
  let scrollToItemSeq = 0;
  let scrollingToItem = false;
  async function scrollToItem(id: string, align: "center" | "start" = "center"): Promise<boolean> {
    const idx = idToIndex.get(id);
    const blockId = idToBlockId.get(id) ?? id;
    if (idx === undefined || !listEl) return false;
    // 若搜索目标落在过程步骤内部，自动展开该回合的过程面板
    const blk = blocks[idx];
    if (blk?.kind === "turn") {
      const inner = blk.items.find((x) => x.id === id);
      if (inner && (inner.kind === "thought" || inner.kind === "tools")) {
        forceOpenTurns[blk.id] = true;
      }
    }
    const seq = ++scrollToItemSeq;
    stickToBottom = false;
    pauseFollow(); // 跳转也算「用户在看历史」：3 秒后按距离决定是否恢复贴底
    ensureRendered(idx);
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    if (seq !== scrollToItemSeq) return false; // 已有更新的定位请求
    const el = document.getElementById("msg-" + blockId) as HTMLElement | null;
    if (!el || !listEl) return false;
    scrollingToItem = true;
    const settled = settleAround(idx);
    try {
      return await placeItem(seq, blockId, el, align);
    } finally {
      for (const s of settled) s.classList.remove("cv-settle");
      if (seq === scrollToItemSeq) scrollingToItem = false;
    }
  }
  async function placeItem(seq: number, id: string, el: HTMLElement, align: "center" | "start"): Promise<boolean> {
    if (!listEl) return false;
    // 邻居已强制排版：先记下实测高度并让占位高度（topPad/botPad）同步，再定位
    measureRendered(true);
    await tick();
    if (seq !== scrollToItemSeq || !listEl) return false;
    const place = (target: HTMLElement): boolean => {
      if (!listEl) return true;
      const listRect = listEl.getBoundingClientRect();
      const rel = target.getBoundingClientRect().top - listRect.top;
      // 比视口还高的条目「居中」等于把开头顶出视口：这种情况按顶部对齐
      const fits = target.offsetHeight < listEl.clientHeight - 48;
      const want = align === "center" && fits ? listEl.clientHeight / 2 - target.offsetHeight / 2 : 24;
      const delta = rel - want;
      if (Math.abs(delta) <= 1) return true;
      lastProgScrollAt = performance.now();
      const before = listEl.scrollTop;
      listEl.scrollTop = Math.max(0, before + delta);
      prevScrollTop = listEl.scrollTop;
      // 已顶到边界（scrollTop 没变）也视为落定，避免空转
      return listEl.scrollTop === before;
    };
    place(el);
    el.classList.remove("flash");
    void el.offsetWidth;
    el.classList.add("flash");
    // 逐帧校验（兜底）：markdown/图片异步撑高仍可能移动目标；邻居已预排版，通常首帧即稳定
    let stable = 0;
    for (let frame = 0; frame < 12 && stable < 2; frame++) {
      await new Promise((r) => requestAnimationFrame(r));
      if (seq !== scrollToItemSeq || !listEl) return false;
      const cur = document.getElementById("msg-" + id) as HTMLElement | null;
      if (!cur) return false;
      stable = place(cur) ? stable + 1 : 0;
    }
    measureRendered(true);
    await tick();
    // 占位高度随实测更新后再校准一次（同一帧内完成，不会画出中间态）
    const fin = document.getElementById("msg-" + id) as HTMLElement | null;
    if (fin && seq === scrollToItemSeq) place(fin);
    return seq === scrollToItemSeq;
  }

  const chatRev = () => app.chatRev[key] ?? 0;

  // 切换会话/历史重载时：窗口重置到最新一页。
  // items.length 用 untrack 读取：否则回放/流式期间每条追加都会重跑本 effect，
  // startIdx 跟着尾巴滑动 → 顶部占位前缀逐条重算（O(n²)，长会话回放直接卡死，
  // 用户表现为"服务繁忙"）。窗口尾随由下方的追加 effect 负责。
  $effect(() => {
    key;
    chatRev();
    untrack(() => {
      endIdx = blocks.length;
      startIdx = Math.max(0, endIdx - CHUNK);
    });
  });

  async function loadOlder() {
    if (!listEl || startIdx === 0) return;
    const first = listEl.querySelector('.msgs-inner > div[id^="msg-"]') as HTMLElement | null;
    const prevTop = first?.offsetTop ?? 0;
    startIdx = Math.max(0, startIdx - CHUNK);
    if (endIdx - startIdx > MAX_RENDER) endIdx = startIdx + MAX_RENDER;
    await tick();
    if (first && first.isConnected && listEl) {
      const delta = first.offsetTop - prevTop;
      if (delta !== 0) {
        lastProgScrollAt = performance.now();
        listEl.scrollTop += delta;
        prevScrollTop = listEl.scrollTop;
      }
    }
    measureRendered(true);
  }

  // 首条 / 末条已渲染消息相对视口顶部的位置（null = 没有渲染任何消息）
  function firstRenderedTop(): number | null {
    if (!listEl) return null;
    const first = listEl.querySelector('.msgs-inner > div[id^="msg-"]') as HTMLElement | null;
    return first ? first.getBoundingClientRect().top - listEl.getBoundingClientRect().top : null;
  }
  // 注意不能用 `div[id^="msg-"]:last-of-type`：:last-of-type 看的是「最后一个 div」，
  // 窗口下面还有底部占位 <div class="win-pad"> 时它永远匹配不到消息（原 extendBottomIfNeeded
  // 就是这样失效的，只是此前尾巴总被整段渲染、没有底部占位，问题被盖住了）
  function lastRenderedEl(): HTMLElement | null {
    if (!listEl) return null;
    const all = listEl.querySelectorAll<HTMLElement>('.msgs-inner > div[id^="msg-"]');
    return all.length ? all[all.length - 1] : null;
  }
  function lastRenderedBottom(): number | null {
    const last = lastRenderedEl();
    return last && listEl ? last.getBoundingClientRect().bottom - listEl.getBoundingClientRect().top : null;
  }
  // 距窗口边缘多近就顺序扩窗（像素）；再远就是「深入占位区」，按比例重开窗
  const EDGE_ZONE = 480;

  // 上翻自动扩窗：视口接近已渲染窗口的顶边即触发。
  // 用 offsetTop（内容坐标系）+ await tick() 同帧补偿，不吞掉用户滚轮惯性、不会橡皮筋回弹。
  let loadingOlder = false;
  async function onListScrollTop() {
    if (loadingOlder || startIdx === 0 || !listEl) return;
    const near = () => {
      const t = firstRenderedTop();
      return t !== null && t > -EDGE_ZONE;
    };
    if (!near()) return;
    loadingOlder = true;
    try {
      for (let round = 0; round < 4; round++) {
        const first = listEl.querySelector('.msgs-inner > div[id^="msg-"]') as HTMLElement | null;
        const prevTop = first?.offsetTop ?? 0;
        const prevStart = startIdx;
        startIdx = Math.max(0, startIdx - CHUNK);
        if (endIdx - startIdx > MAX_RENDER) endIdx = startIdx + MAX_RENDER;
        await tick();
        if (!listEl) break;
        if (first && first.isConnected) {
          const delta = first.offsetTop - prevTop;
          if (delta !== 0) {
            lastProgScrollAt = performance.now();
            listEl.scrollTop += delta;
            prevScrollTop = listEl.scrollTop;
          }
        }
        measureRendered(true);
        if (startIdx === 0 || startIdx === prevStart) break;
        if (!near()) break;
      }
    } finally {
      loadingOlder = false;
    }
  }

  // 下探扩窗：同帧用 offsetTop 锚定，避免顶部回收时视线跳动或吞掉滚轮。
  let extendingBottom = false;
  async function extendBottomIfNeeded() {
    if (extendingBottom || newerHidden === 0 || !listEl) return;
    const bottom = lastRenderedBottom();
    if (bottom === null || bottom - listEl.clientHeight > EDGE_ZONE) return;
    const anchor = lastRenderedEl();
    const prevTop = anchor?.offsetTop ?? 0;
    extendingBottom = true;
    try {
      endIdx = Math.min(blocks.length, endIdx + CHUNK);
      if (endIdx - startIdx > MAX_RENDER) startIdx = endIdx - MAX_RENDER;
      await tick();
      if (anchor && anchor.isConnected && listEl) {
        const delta = anchor.offsetTop - prevTop;
        if (delta !== 0) {
          lastProgScrollAt = performance.now();
          listEl.scrollTop += delta;
          prevScrollTop = listEl.scrollTop;
        }
      }
      measureRendered(true);
    } finally {
      extendingBottom = false;
    }
  }

  // 定位上一条发出的消息气泡：按「会话历史顺序」逐条向上，而不是按视口位置。
  // 旧实现取「视口顶部第一个底边超过 +80px 的条目」作起点并包含它本身：刚定位到的消息
  // 顶部对齐在 +24px，正好被选为起点 → 再点还是它自己（原地重定位 + 闪烁，看起来没反应，
  // 只有手动滚开后才继续往上）。现在：
  // 1) 记住上一次 ↑ 的目标；视口没被用户挪动（或定位仍在进行中）时，直接从它的前一条找；
  // 2) 否则按视口几何取起点：只把「开头已在视口顶线之上」的条目算作上方（开头可见的不算）。
  let prevJump: { id: string; top: number } | null = null;
  function viewportAnchorIndex(): number {
    if (!listEl) return items.length - 1;
    const line = listEl.getBoundingClientRect().top + 20; // 定位落点是 +24px，留 4px 容差
    let cur = startIdx - 1; // 窗口里没有条目在顶线之上：起点落在顶部占位区（窗口之前）
    for (const el of listEl.querySelectorAll<HTMLElement>('.msgs-inner > div[id^="msg-"]')) {
      if (el.getBoundingClientRect().top >= line) break;
      cur = idToIndex.get(el.id.slice(4)) ?? cur;
    }
    return cur;
  }
  async function jumpToPrevUserMessage() {
    if (!blocks.length || !listEl) return;
    let from: number;
    const lastIdx = prevJump ? idToIndex.get(prevJump.id) : undefined;
    if (prevJump && lastIdx !== undefined && (scrollingToItem || Math.abs(listEl.scrollTop - prevJump.top) < 8)) {
      from = lastIdx - 1;
    } else {
      from = viewportAnchorIndex();
    }
    let target = -1;
    for (let i = Math.min(from, blocks.length - 1); i >= 0; i--) {
      if (blocks[i].kind === "user") { target = i; break; }
    }
    if (target < 0) { toast("info", t("没有更早的发出的消息")); return; }
    const id = blocks[target].id;
    prevJump = { id, top: Number.NaN }; // 定位进行中：连点时按 id 继续向上
    const ok = await scrollToItem(id, "start");
    if (ok && listEl && prevJump?.id === id) prevJump = { id, top: listEl.scrollTop };
  }
  const sessionId = $derived(app.bindingSession[key] ?? null);
  const bindingTitle = $derived(app.bindingTitleMap[key] ?? null);

  const sessionInfo = $derived(app.sessionInfo[key] ?? null);
  const models = $derived(sessionInfo?.response?.models?.availableModels ?? []);
  const currentModel = $derived(sessionInfo?.response?.models?.currentModelId ?? sessionInfo?.response?.models?.currentModel ?? "");
  const status = $derived(app.agentStatus[app.agent]);
  const streaming = $derived(app.streaming[key] ?? false);
  const loadingHere = $derived(app.chatLoading[key] ?? false);
  const sessionBusy = $derived(app.sessionBusy[key] ?? false);
  const sessionOccupied = $derived(app.sessionOccupied[key] ?? false);
  /** 适配器明确报告会话被占用（跨进程写锁 / 所有权冲突）。 */
  function isOccupiedError(msg: string): boolean {
    return /\block(ed)?\b|EBUSY|in use|already (open|owned|active)|ownership|another (process|client)|被占用|占用中/i.test(msg);
  }

  // Only session identity is reactive here. Draft keystrokes must not reload
  // the transcript or reset scroll following. All async work uses captured data.
  $effect(() => {
    const ctxId = ctx?.id;
    const agent = app.agent;
    if (!ctxId || !agent) return;
    const context: Context = untrack(() => ({ ...ctx! }));
    const k = chatKey(ctxId, agent);
    let cancelled = false;
    const loadId = nextId();
    untrack(() => {
      stickToBottom = true;
      input = app.drafts[k] ?? "";
      touchChat(k);
      // 显式初始化新 key 的 chat 数组：Svelte 5 的动态属性访问
      // (app.chat[key]) 在 key 变化时可能不触发 $derived 失效——
      // 写入空数组强制 items 重算，清掉上一个 key 的残留渲染
      if (!app.chat[k]) app.chat[k] = [];
      endIdx = Math.min(app.chat[k].length, CHUNK);
      startIdx = 0;
      app.chatLoadId[k] = loadId;
      app.chatLoading[k] = true;
      const valid = () => !cancelled && app.chatLoadId[k] === loadId;
      void (async () => {
        try {
          // 读取期间绑定被并发改写（session-ready/重绑）时重读，而不是直接放弃——
          // 否则界面会停在「未绑定会话」且不加载历史
          let b: Awaited<ReturnType<typeof api.bindingGet>> = null;
          for (let attempt = 0; ; attempt++) {
            const revision = app.bindingRev[k] ?? 0;
            b = await api.bindingGet(ctxId, agent);
            if (!valid()) return;
            if ((app.bindingRev[k] ?? 0) === revision) break;
            if (attempt >= 2) return;
          }
          const sid = b?.session_id ?? null;
          adoptBinding(k, sid);
          app.bindingTitleMap[k] = b?.title ?? null;
          // 切回上下文时对齐后端实际运行态：若前端残留 streaming 而后端已收尾，立刻复位；
          // 若后端仍在运行则恢复停止按钮可见
          if (b?.status === "running") {
            app.streaming[k] = true;
          } else if (app.streaming[k] && !app.promptRequests[k]) {
            finishTurn(agent, ctxId);
          }
          const boundRevision = app.bindingRev[k] ?? 0;
          const sameBinding = () => valid() && app.bindingSession[k] === sid && (app.bindingRev[k] ?? 0) === boundRevision;
          if (!app.chat[k]?.length && !app.streaming[k]) {
            const local = await loadChatLocal(k, sid);
            if (!sameBinding()) return;
            if (local && !app.chat[k]?.length) {
              app.chat[k] = local;
              app.chatSession[k] = sid;
              app.chatRev[k] = (app.chatRev[k] ?? 0) + 1;
            }
          }
          if (sid && !app.streaming[k] && sameBinding()) {
            // 每次进入都从适配器重放最新历史（缓存只用于即时渲染，不作为跳过刷新的理由）。
            // 外部客户端占用会话时 session/load 可能失败或返回部分数据——
            // 失败保留现有缓存并提示"会话可能被其他客户端使用"。
            try {
              const rows = await api.acpSessionBind(context, agent, sid, b?.title ?? undefined, true);
              if (sameBinding() && !app.streaming[k]) {
                // 不支持重放的适配器（官方 dsh 的 resume）返回空：保留本地缓存，不清空。
                if (rows.length || !app.chat[k]?.length) setChatRows(k, rows, sid);
                app.sessionOccupied[k] = false;
              }
            } catch (e) {
              if (sameBinding()) {
                // 只有明确的占用 / 锁冲突才提示「被其他客户端使用」；绑定变化、轮次进行中、
                // cwd 不匹配、连接失败等都保留缓存静默处理，原因写入日志便于排查。
                const msg = String(e);
                app.sessionOccupied[k] = isOccupiedError(msg);
                if (!/会话绑定已变化|会话正在进行中/.test(msg)) api.uiLog("warn", `[${agent}] 历史刷新失败，保留本地缓存：${msg}`);
              }
            }
          }
        } catch { /* a failed background refresh must preserve existing history */ }
        finally {
          if (app.chatLoadId[k] === loadId) app.chatLoading[k] = false;
        }
      })();
    });
    return () => {
      cancelled = true;
      if (app.chatLoadId[k] === loadId) app.chatLoading[k] = false;
    };
  });

  // follow the bottom: on session switch AND after every history load/clear
  // (chatRev bump) force-anchor to the latest message; while streaming, every
  // appended chunk/text growth re-anchors the view.
  let lastKeyScrolled = "";
  let lastRevSeen: Record<string, number> = {};
  let followSeenN = 0;
  let followSeenTail = 0;

  // ============ 贴底与手动滚动：用户上翻后绝不定时拽回底部 ============
  // 仅在以下场景恢复贴底：用户手动滚回底部（dist < 40）、点击 ↓、发送新消息、切换会话。
  let lastUserScrollAt = 0;
  let draggingScrollbar = false;
  function resetFollowPause() {
    // 保留空壳函数以兼容既有调用点
  }
  function pauseFollow() {
    stickToBottom = false;
  }
  function noteUserScroll() {
    lastUserScrollAt = performance.now();
  }
  function onMsgsWheel(e: WheelEvent) {
    if (e.deltaY === 0) return;
    lastUserScrollAt = performance.now();
    if (e.deltaY < 0 && listEl && listEl.scrollTop > 0) {
      stickToBottom = false;
    }
  }
  function onMsgsPointerDown(e: PointerEvent) {
    // 只认滚动条区域（点在 .msgs 自身、且位于内容宽度之外）
    if (!listEl || e.target !== listEl || e.offsetX < listEl.clientWidth) return;
    draggingScrollbar = true;
    stickToBottom = false;
    lastUserScrollAt = performance.now();
    const up = () => {
      draggingScrollbar = false;
      noteUserScroll();
      if (listEl && newerHidden === 0) {
        const dist = listEl.scrollHeight - listEl.scrollTop - listEl.clientHeight;
        if (dist < 40) stickToBottom = true;
      }
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
    };
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  }
  function onMsgsKeydown(e: KeyboardEvent) {
    if (["PageUp", "ArrowUp", "Home"].includes(e.key)) {
      stickToBottom = false;
      noteUserScroll();
    } else if (["PageDown", "ArrowDown", "End", " "].includes(e.key)) {
      noteUserScroll();
    }
  }
  $effect(() => {
    const k = key;
    const n = blocks.length;
    const itemN = items.length;
    const tailLen = items[itemN - 1]?.text.length ?? 0;
    const rev = app.chatRev[k] ?? 0;
    if (n > endIdx) {
      if (stickToBottom) {
        endIdx = n;
        if (endIdx - startIdx > MAX_RENDER) startIdx = endIdx - MAX_RENDER;
      } else if (endIdx - startIdx < MAX_RENDER) {
        endIdx = Math.min(n, startIdx + MAX_RENDER);
      }
    }
    if (k !== lastKeyScrolled) {
      lastKeyScrolled = k;
      lastRevSeen[k] = rev;
      stickToBottom = true;
      prevJump = null;
    } else if (rev !== (lastRevSeen[k] ?? 0)) {
      // 历史加载完成（或清空重开）：无条件定位到底部
      lastRevSeen[k] = rev;
      stickToBottom = true;
      prevJump = null;
    }
    followSeenN = itemN;
    followSeenTail = tailLen;
    if (!stickToBottom || !listEl) return;
    scrollToBottom();
  });

  // 程序滚动时间戳：浏览器在内容撑高时触发的 scroll 事件不是用户操作，不能据此取消贴底。
  let lastProgScrollAt = 0;
  let prevScrollTop = 0;
  let scrollBottomScheduled = false;
  function scrollToBottom() {
    if (!listEl || !stickToBottom) return;
    // rAF 合并：流式追加/缩放时 ResizeObserver 可能每帧多次触发
    if (scrollBottomScheduled) return;
    scrollBottomScheduled = true;
    requestAnimationFrame(() => {
      scrollBottomScheduled = false;
      // 关键：若在排队期间用户向上滚轮/拖滚动条取消了 stickToBottom，绝不能再把用户拽回底部
      if (!listEl || !stickToBottom) return;
      lastProgScrollAt = performance.now();
      listEl.scrollTop = listEl.scrollHeight;
      prevScrollTop = listEl.scrollTop;
    });
  }
  let prevClientH = 0;
  function onScroll() {
    if (!listEl) return;
    const now = performance.now();
    const viewportChanged = listEl.clientHeight !== prevClientH;
    prevClientH = listEl.clientHeight;
    const userActive = draggingScrollbar || now - lastUserScrollAt < 400;
    if (draggingScrollbar) lastUserScrollAt = now;
    if (!userActive && now - lastProgScrollAt < 200) {
      prevScrollTop = listEl.scrollTop;
      return;
    }
    const scrolledUp = listEl.scrollTop < prevScrollTop - 2;
    prevScrollTop = listEl.scrollTop;
    if (scrolledUp) {
      stickToBottom = false;
    }
    if (viewportChanged) return;
    if (scrolledUp) {
      if (startIdx > 0) {
        const t = firstRenderedTop();
        if (t !== null && t > 240) void navigatePadIfNeeded();
        else if (t !== null && t > -EDGE_ZONE) void onListScrollTop();
      }
      return;
    }
    const dist = listEl.scrollHeight - listEl.scrollTop - listEl.clientHeight;
    if (dist < 40 && newerHidden === 0 && !draggingScrollbar) {
      stickToBottom = true;
    }
    if (newerHidden > 0) {
      const b = lastRenderedBottom();
      if (b !== null && b < listEl.clientHeight - 240) void navigateBottomPadIfNeeded();
      else void extendBottomIfNeeded();
    }
  }

  // 拖动滚动条直接跳进顶部占位区深处：按滚动比例换算目标索引，整窗重开到该处，
  // 而不是从当前窗口按 30 条逐步扩（那要滚很多轮才能把数千像素占位消费完）。
  let lastNavAt = 0;
  async function navigatePadIfNeeded() {
    if (!listEl || startIdx === 0 || topPad <= 0) return;
    if (performance.now() - lastNavAt < 400) return; // 防重排风暴下连环重开窗
    lastNavAt = performance.now();
    const firstTop = firstRenderedTop();
    if (firstTop === null || firstTop < 240) return; // 首条已接近视口顶部，走正常分块扩窗路径
    const frac = Math.min(0.999, Math.max(0, listEl.scrollTop / Math.max(1, topPad)));
    const target = Math.max(0, Math.min(startIdx - 1, Math.round(frac * startIdx)));
    const targetId = blocks[target]?.id;
    if (!targetId) return;
    // 交给统一定位原语：开窗 + 逐帧收敛（占位条目补排版会移动目标）
    await scrollToItem(targetId, "start");
  }

  // 对称：拖动滚动条跳进底部占位区深处（搜索/时间轴跳到中部历史后再往下拖）
  async function navigateBottomPadIfNeeded() {
    if (!listEl || newerHidden === 0 || botPad <= 0) return;
    if (performance.now() - lastNavAt < 400) return;
    lastNavAt = performance.now();
    const bottom = lastRenderedBottom();
    if (bottom === null || bottom > listEl.clientHeight - 240) return;
    // 视口顶部落在底部占位里的比例 → 换算成 [endIdx, items.length) 里的目标索引
    const padStart = listEl.scrollTop + bottom; // 占位区在滚动坐标系里的起点
    const frac = Math.min(0.999, Math.max(0, (listEl.scrollTop - padStart) / Math.max(1, botPad)));
    const target = Math.min(blocks.length - 1, endIdx + Math.floor(frac * newerHidden));
    const targetId = blocks[target]?.id;
    if (!targetId) return;
    await scrollToItem(targetId, "start");
  }

  // 内容高度一变（历史重放渲染完成、流式追加、图片/字体加载）即贴底：
  // Markdown 渲染晚于滚动赋值时，仅靠 effect/rAF 会停在半空。
  // 跟随元素本身：元素被重建时自动改观察新节点
  $effect(() => {
    const el = msgsInnerEl;
    if (!el) return;
    const ro = new ResizeObserver(() => {
      if (stickToBottom && listEl) scrollToBottom();
    });
    ro.observe(el);
    return () => ro.disconnect();
  });

  async function newSession() {
    if (!ctx) return;
    const context = { ...ctx }, agent = app.agent, opKey = key;
    if (app.streaming[opKey] || app.sessionBusy[opKey] || app.chatLoading[opKey]) {
      toast("warn", t("会话正在进行中，请先停止"));
      return;
    }
    app.sessionBusy[opKey] = true;
    invalidateBindingRead(opKey);
    try {
      // 已绑定时才需确认（旧会话在 AI 端仍保留，可随时用「绑定」切回）
      if (app.bindingSession[opKey] && !(await confirmDialog({ title: t("新建会话"), message: t("创建新会话？当前绑定的 AI 会话将被解绑（AI 端历史仍保留）。") }))) return;
      // Backend creates first, then atomically replaces binding+snapshot. Failure
      // preserves the old history for every adapter, not only DeepSeek.
      const sid = await api.acpSessionNew(context, agent, true);
      adoptBinding(opKey, sid);
      clearChat(opKey);
      app.chatSession[opKey] = sid;
      app.bindingTitleMap[opKey] = t("新会话");
      if (key === opKey) stickToBottom = true;
      toast("ok", t("已创建新会话（{agent}）", { agent: agentLabel(agent) }));
    } catch (e) { toast("error", String(e)); }
    finally { app.sessionBusy[opKey] = false; }
  }


  async function send() {
    if (!ctx || sending || loadingHere || sessionBusy) return;
    const text = input.trim();
    if (!text && !pendingImages.length) return;
    const turnCtx = { ...ctx }, turnAgent = app.agent, turnKey = key;
    const requestId = nextId();
    const imgs = pendingImages.map((p) => ({ data: p.data, mime: p.mime }));
    input = "";
    app.drafts[turnKey] = "";
    clearDraftImages(turnKey);
    stickToBottom = true;
    app.promptRequests[turnKey] = requestId;
    app.pendingMessage[turnKey] = pushLocal(turnKey, {
      kind: "user",
      text: text + (imgs.length ? `\n\n[图片 ×${imgs.length}]` : ""),
      time: formatNowTimestamp(),
    });
    app.streaming[turnKey] = true;
    emitSkinEvent("message.send");
    let promptFailed = false;
    try {
      const res = await api.acpPrompt(turnCtx, turnAgent, text, imgs, requestId);
      const stop = res?.stopReason ?? "end_turn";
      if (stop !== "end_turn" && key === turnKey) toast("info", t("回合结束（{reason}）", { reason: String(stop) }));
    } catch (e) {
      promptFailed = true;
      // A late error from an old request must not pollute a replacement session.
      if (app.promptRequests[turnKey] === requestId) {
        pushLocal(turnKey, { kind: "error", text: String(e) });
        if (key === turnKey) emitSkinEvent("agent.error");
      }
    } finally {
      // A started turn is completed by its matching status event; do not discard
      // queued final chunks just because the invoke promise resolved first.
      // However if the invoke rejected, always settle so the composer never stays stuck.
      if (promptFailed || app.activeTurn[turnKey]?.turnId !== requestId) finishTurn(turnAgent, turnCtx.id, requestId);
    }
  }

  // ---------- 定时发送 ----------
  let schedOpen = $state(false);
  let schedAt = $state("");
  const mySched = $derived(scheduledFor(ctx?.id ?? null, app.agent));
  function toLocalInput(ms: number): string {
    const d = new Date(ms);
    const p = (n: number) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}`;
  }
  function openSched() {
    if (!schedOpen) schedAt = toLocalInput(Date.now() + 10 * 60_000);
    schedOpen = !schedOpen;
  }
  function schedPlus(min: number) {
    schedAt = toLocalInput(Date.now() + min * 60_000);
  }
  function scheduleSend() {
    if (!ctx) return;
    const text = input.trim();
    if (!text) {
      toast("warn", t("请先输入要定时发送的内容"));
      return;
    }
    const at = new Date(schedAt).getTime();
    if (!schedAt || Number.isNaN(at)) {
      toast("warn", t("请选择发送时间"));
      return;
    }
    if (at <= Date.now()) {
      toast("warn", t("发送时间需晚于现在"));
      return;
    }
    if (pendingImages.length) toast("warn", t("定时发送仅包含文字，图片已保留在输入框"));
    addScheduledSend(ctx, app.agent, text, at);
    input = "";
    app.drafts[key] = "";
    schedOpen = false;
    toast("ok", t("将于 {at} 发送", { at: fmtAt(at) }));
  }

  async function stop() {
    if (!ctx) return;
    try {
      const running = await api.acpCancel(ctx.id, app.agent);
      if (running) {
        toast("info", t("已发送取消请求"));
      } else {
        // 后端已无进行中的回合（适配器断开/重启或幽灵运行态）：直接复位界面并明确提示
        finishTurn(app.agent, ctx.id);
        toast("warn", t("底层已无活跃会话，已将运行状态刷新为已结束"));
      }
    } catch (e) {
      finishTurn(app.agent, ctx.id);
      toast("error", String(e));
    }
  }

  async function setModel(modelId: string) {
    if (!ctx) return;
    try {
      await api.acpSetConfigOption(ctx.id, app.agent, "model", modelId, sessionId ?? undefined);
      toast("ok", t("模型已切换"));
    } catch (e) {
      toast("error", String(e));
    }
  }

  // 通用会话配置条：codex models + zcode configOptions(select)
  // raw：适配器原始值（dsh 的 model 是 ["provider","model"] 复合数组，须原样回传）
  type CfgOpt = { value: string; name: string; raw?: unknown };
  // placeholder：仅占位显示（如 DeepSeek 连接前），不可选择、不发给适配器
  type CfgItem = { id: string; label: string; value: string; options: CfgOpt[]; placeholder?: boolean };

  // 适配器给出的 id/name 多为英文，这里映射为中文；未收录的原样展示
  const OPT_LABELS: Record<string, string> = {
    model: "模型",
    mode: "模式",
    thinking: "思考等级",
    thought: "思考等级",
    "thought level": "思考等级",
    thought_level: "思考等级",
    reasoning: "思考等级",
    "reasoning_effort": "思考等级",
    "reasoning-effort": "思考等级",
    effort: "思考等级",
    verbosity: "回答详细度",
    approval: "审批模式",
    approval_policy: "审批模式",
    sandbox: "沙箱模式",
    sandbox_mode: "沙箱模式",
    "collaboration-mode": "协作模式",
    collaboration_mode: "协作模式",
  };
  const OPT_VALUES: Record<string, string> = {
    // zcode 模式（CONFIG_META.mode）
    plan: "规划",
    build: "构建",
    edit: "编辑",
    yolo: "自动执行",
    auto: "自动",
    "accept-edits": "自动接受编辑",
    "accept edits": "自动接受编辑",
    accept_edits: "自动接受编辑",
    bypasspermissions: "完全允许",
    // 思考等级（GLM low/high/max 等）
    off: "关闭",
    none: "无",
    minimal: "极简",
    low: "低",
    medium: "中",
    high: "高",
    xhigh: "极高",
    max: "最高",
    // codex 侧常见值
    concise: "简洁",
    default: "默认",
    detailed: "详细",
    never: "从不",
    all: "全部",
    "on-request": "按需",
    "on-failure": "失败时",
    untrusted: "不可信时确认",
    "read-only": "只读",
    agent: "自动批准",
    "agent-full-access": "完全访问",
    "workspace-write": "工作区可写",
    "danger-full-access": "完全访问",
  };
  const MODE_NAMES: Record<string, string> = {
    // zcode 会话模式
    plan: "规划",
    build: "构建",
    edit: "编辑",
    yolo: "自动执行",
    auto: "自动",
    // codex 会话模式（id）
    "read-only": "只读",
    agent: "自动批准",
    "agent-full-access": "完全访问",
    write: "编辑",
    ask: "询问",
    execute: "执行",
    code: "编码",
    architect: "架构",
    "accept-edits": "自动接受编辑",
    acceptedits: "自动接受编辑",
    accept_edits: "自动接受编辑",
    bypasspermissions: "完全允许",
    default: "默认",
  };
  // codex 等适配器直接给英文模式名（无独立 id 时）按 name 匹配
  const MODE_NAME_TEXT: Record<string, string> = {
    "approve for me": "自动批准",
    "ask for approval": "询问批准",
    "full access": "完全访问",
    "agent (full access)": "Agent 执行（完全访问）",
    "read only": "只读",
    "accept edits": "自动接受编辑",
  };
  const zhMode = (name: string, id?: string) =>
    MODE_NAMES[(id ?? "").toLowerCase()] ?? MODE_NAMES[name.toLowerCase()] ?? MODE_NAME_TEXT[name.toLowerCase()] ?? name;
  const zhLabel = (id: string | undefined, fallback: string) =>
    t((id ? OPT_LABELS[id.toLowerCase()] : undefined) ?? OPT_LABELS[fallback.toLowerCase()] ?? fallback);
  const zhValue = (v: string) => t(OPT_VALUES[v.toLowerCase()] ?? v);

  const caps = $derived.by(() => {
    const c = app.agentCaps[app.agent];
    if (c) return c as { models?: SessionReadyInfo["response"]["models"]; configOptions?: any[] };
    return {} as { models?: SessionReadyInfo["response"]["models"]; configOptions?: any[] };
  });

  // 显示层允许 caps 兜底（恢复会话的 session-ready 常不带 models/configOptions，
  // 没有兜底配置栏会整个消失）；选到过期 id 的 -32602 由 setCfg 的错误分支处理
  const liveModels = $derived(sessionInfo?.response?.models ?? caps.models ?? null);

  const cfgItems = $derived.by((): CfgItem[] => {
    const out: CfgItem[] = [];
    // 展平分组选项：dsh 的 model 项是 {group,name,options:[...]} 嵌套结构，
    // 不展平会把整组压成一个 value 为 "undefined" 的 "DeepSeek" 项
    const mapOpts = (list: any[]) => {
      const flat: any[] = [];
      for (const x of list ?? []) {
        if (x && x.value === undefined && Array.isArray(x.options)) flat.push(...x.options);
        else flat.push(x);
      }
      return flat.map((x: any) => {
        const v = String(x.value);
        const zh = zhValue(v);
        // 值有中文映射用映射；否则尝试按英文名映射；都没有保留原名
        const name = zh !== v ? zh : t(MODE_NAME_TEXT[String(x.name ?? "").toLowerCase()] ?? x.name);
        return { value: v, name, raw: x.value };
      });
    };
    let cfgOpts: any[] = sessionInfo?.response?.configOptions ?? caps.configOptions ?? [];
    for (const o of cfgOpts) {
      if (o.type && o.type !== "select") continue;
      if (out.some((x) => x.id === o.id)) continue;
      // 模型项必须用 configOptions 里的 value：适配器只认自己给出的 id。
      // models 能力的 modelId 是"模型 (思考等级)"复合 id，codex 会报 -32602。
      const opts = mapOpts(o.options ?? []);
      if (!opts.length) continue;
      out.push({ id: o.id, label: zhLabel(o.id, o.name ?? o.id), value: String(o.currentValue ?? ""), options: opts });
    }
    // 回退：适配器没提供 model 配置项时才用 models 能力
    const models = liveModels;
    if (!out.some((x) => x.id === "model") && models?.availableModels?.length) {
      const cur = models.currentModelId ?? models.currentModel ?? "";
      out.push({
        id: "model",
        label: t("模型"),
        value: cur,
        options: models.availableModels.map((m) => ({ value: m.modelId, name: m.name })),
      });
    }
    // DeepSeek 连接前没有模型列表：只占位提示，不伪造可选项。dsh 的模型值是
    // ["provider","model"] 复合数组，写死的字符串值发过去会被拒绝（且被静默吞掉），
    // 写进 agentCaps 还会被 session-ready 合并后持久化成假的能力缓存。
    if (app.agent === "deepseek" && !out.some((x) => x.id === "model")) {
      out.push({
        id: "model",
        label: t("模型"),
        value: "",
        options: [{ value: "", name: t("连接后加载模型列表") }],
        placeholder: true,
      });
    }
    // 固定从左到右排序（执行后动作固定最左）：模型 → 模式 → 思考等级 → 其他
    const cfgRank = (id: string): number => {
      const k = id.toLowerCase();
      if (k === "model") return 0;
      if (k === "mode") return 1;
      if (
        k === "thinking" ||
        k === "thought" ||
        k === "thought level" ||
        k === "thought_level" ||
        k === "reasoning" ||
        k === "reasoning_effort" ||
        k === "reasoning-effort" ||
        k === "effort"
      )
        return 2;
      if (k === "approval" || k === "approval_policy" || k === "sandbox" || k === "sandbox_mode" || k === "collaboration-mode" || k === "collaboration_mode")
        return 3;
      return 10;
    };
    return out
      .map((item, idx) => ({ item, idx, rank: cfgRank(item.id) }))
      .sort((a, b) => a.rank - b.rank || a.idx - b.idx)
      .map((x) => x.item);
  });

  function setCfg(id: string, value: string) {
    const agent = app.agent, cfgKey = key, contextId = ctx?.id, sid = sessionId;
    if (sessionBusy || loadingHere) return;
    if (cfgItems.find((x) => x.id === id)?.placeholder) return;
    // 失败时回滚用：必须在写入新偏好之前取旧值
    const prevPref = app.cfgPref[`${agent}:${id}`];
    // 记住用户选择：跨会话/重启生效（session-ready 后自动回放）
    saveCfgPref(agent, id, value);
    // 回传适配器原始值（dsh 的复合数组值不能压成逗号串）
    const item = cfgItems.find((x) => x.id === id);
    const raw = item?.options.find((o) => o.value === value)?.raw;
    const send = raw !== undefined ? raw : value;
    const prevValue = item?.value;
    // 更新本地显示（无论是否已有会话）
    if (id === "model" && sessionInfo?.response?.models) sessionInfo.response.models.currentModelId = value;
    if (sessionInfo?.response?.configOptions) {
      const opt = sessionInfo.response.configOptions.find((o) => o.id === id);
      if (opt) opt.currentValue = value;
    }
    if (!sessionId) {
      // 会话尚未创建：暂存，session-ready 后自动应用（存原始值以正确回传适配器）
      app.pendingCfg[cfgKey] ??= {};
      app.pendingCfg[cfgKey][id] = send;
      toast("info", t("已记录选择，创建会话后自动应用"));
      return;
    }
    if (!contextId) return;
    void api
      .acpSetConfigOption(contextId, agent, id, send, sid ?? undefined)
      .then(() => toast("ok", t("已应用")))
      .catch((e) => {
        const msg = String(e);
        // 适配器拒绝了切换：界面与记忆回滚到原值，避免显示一个实际没生效的选项
        const live = app.sessionInfo[cfgKey];
        if (prevValue !== undefined && live?.response && app.chatSession[cfgKey] === sid) {
          if (id === "model" && live.response.models) live.response.models.currentModelId = prevValue;
          const opt = live.response.configOptions?.find((o) => o.id === id);
          if (opt) opt.currentValue = prevValue;
        }
        if (prevPref !== undefined) saveCfgPref(agent, id, prevPref);
        else clearCfgPref(agent, id);
        if (agent === "zcode" && id === "model" && msg.includes("switch failed")) {
          toast("error", t("切换模型失败：当前 ZCode 适配器版本较旧，恢复的历史会话无法切换到第三方模型。请到「设置 → Agent 管理 → ZCode」点「更新适配器」后重新连接。"));
        } else if (msg.includes("-32602") || msg.includes("Invalid params")) {
          // 会话真实列表与界面不一致（caps 缓存过期/会话列表变化）：
          // 清掉缓存，重连后拿适配器真实列表
          delete app.agentCaps[agent];
          void api.settingsSet("caps." + agent, "").catch(() => {});
          toast(
            "error",
            t("该选项在当前会话不可用（列表已过期）。请切换会话或重新打开当前上下文后重试。"),
          );
        } else {
          toast("error", msg);
        }
      });
  }

  // 会话配置记忆：session-ready / 重放刷新后，把用户记住的配置（模型/模式等）
  // 重新套用，避免被适配器默认值刷掉。无记忆时，给支持"完全访问"类档位的
  // 配置项一次性套默认完全访问（用户随后可改，改动即被记住）。
  let cfgAppliedKey = "";
  // 正在飞行的自动回放请求数（v0.3.9 用布尔值：当某个会话无需回放任何项时没有
  // 请求去把它复位，之后所有会话的配置记忆都被永久跳过）
  let cfgInflight = $state(0);
  let cfgAppliedSession = "";
  $effect(() => {
    const info = sessionInfo;
    const sid = sessionId;
    if (!info?.response || !sid || !ctx) return;
    const sig = JSON.stringify(info.response.configOptions ?? []) + JSON.stringify(info.response.models ?? {});
    if (sig === cfgAppliedKey) return;
    // 同一会话只自动回放一次；正在回放时跳过——防止「回放→session-ready 刷新→
    // 再回放」的 IPC 风暴（曾把 Win32 消息队列灌爆导致整个应用假死）。
    // cfgInflight 是 $state：请求飞完归零会重跑本 effect，期间被跳过的新会话得以补做
    if (cfgInflight > 0 || cfgAppliedSession === sid) return;
    cfgAppliedKey = sig;
    cfgAppliedSession = sid;
    for (const item of cfgItems) {
      if (item.placeholder) continue;
      const remembered = app.cfgPref[`${app.agent}:${item.id}`];
      const desired = remembered ?? (item.id === "model" ? undefined : fullAccessDefault(item.id, item.options.map((o) => o.value)));
      if (!desired || desired === item.value) continue;
      if (!item.options.some((o) => o.value === desired)) continue;
      // 本地立即生效 + 适配器同步（失败静默：个别项可能在当前会话不可切换）
      if (item.id === "model" && info.response.models) info.response.models.currentModelId = desired;
      const opt = info.response.configOptions?.find((o) => o.id === item.id);
      if (opt) opt.currentValue = desired;
      saveCfgPref(app.agent, item.id, desired);
      // 发送适配器原始值（dsh 复合数组值不能压成字符串）
      const sendRaw = item.options.find((o) => o.value === desired)?.raw;
      cfgInflight++;
      void api
        .acpSetConfigOption(ctx.id, app.agent, item.id, sendRaw !== undefined ? sendRaw : desired, sid)
        .catch(() => {})
        .finally(() => {
          cfgInflight = Math.max(0, cfgInflight - 1);
        });
    }
  });

  // 旧模型下线时自动迁移到可用列表的第一个
  $effect(() => {
    if (!models.length || !ctx) return;
    if (currentModel && models.some((m) => m.modelId === currentModel)) return;
    const target = models[0]?.modelId;
    if (target && currentModel) {
      // 仅在已设置过模型时迁移；未设置时交由适配器默认
      void api
        .acpSetConfigOption(ctx.id, app.agent, "model", target)
        .then(() => {
          if (sessionInfo?.response?.models) sessionInfo.response.models.currentModelId = target;
          toast("info", t("原模型已下线，已切换为 {model}", { model: models[0]?.name ?? target }));
        })
        .catch(() => {});
    }
  });

  // ---------- Ctrl+F 正文搜索 ----------
  let searchOpen = $state(false);
  let searchQuery = $state("");
  let searchHits = $state<{ id: string; text: string; index: number }[]>([]);
  let searchIdx = $state(-1);

  function onPageKeydown(e: KeyboardEvent) {
    // 焦点在其它有自己查找功能的区域（如文件查看器，标记 data-find-scope）时不抢 Ctrl+F；
    // 那边已 preventDefault/stopPropagation，这里再兜一层
    if (e.defaultPrevented) return;
    const scope = (e.target as Element | null)?.closest?.("[data-find-scope]");
    if (scope && scope.getAttribute("data-find-scope") !== "chat") return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
      e.preventDefault();
      openSearch();
    } else if (
      e.key === "Escape" &&
      !e.isComposing &&
      streaming &&
      app.tab === "chat" &&
      !searchOpen &&
      !app.searchOpen &&
      !app.settingsOpen &&
      !app.overlay &&
      !schedOpen
    ) {
      e.preventDefault();
      void stop();
    }
  }

  $effect(() => {
    window.addEventListener("keydown", onPageKeydown);
    return () => window.removeEventListener("keydown", onPageKeydown);
  });

  function openSearch() {
    searchOpen = true;
    stickToBottom = false;
    setTimeout(() => (document.querySelector(".chat-search input") as HTMLInputElement | null)?.focus(), 30);
  }

  function runSearch() {
    const q = searchQuery.trim().toLowerCase();
    if (!q) {
      searchHits = [];
      searchIdx = -1;
      return;
    }
    // 下划线标识符（文件名、函数名、命令参数）多半出现在工具调用里，思考 / 工具卡片也纳入搜索
    searchHits = items
      .map((it, index) => ({ id: it.id, text: searchableText(it), index }))
      .filter((it) => it.text.toLowerCase().includes(q));
    searchIdx = searchHits.length ? searchIdx >= 0 && searchIdx < searchHits.length ? searchIdx : 0 : -1;
    jumpToHit();
  }

  const toolSearchCache = new WeakMap<object, { sig: string; text: string }>();
  function searchableText(it: DisplayItem): string {
    if (it.kind !== "tools" || !it.tools?.length) return it.text ?? "";
    // 工具卡片会原地合并更新：用「数量 + 状态 + 标题」做签名，变了就重建
    const sig = it.tools.map((tc) => `${tc.status ?? ""}:${tc.title ?? ""}`).join("|");
    const hit = toolSearchCache.get(it.tools);
    if (hit && hit.sig === sig) return hit.text;
    const parts: string[] = [];
    for (const tc of it.tools) {
      if (tc.title) parts.push(tc.title);
      for (const l of tc.locations ?? []) parts.push(l.path);
      if (tc.rawInput != null) {
        try { parts.push((typeof tc.rawInput === "string" ? tc.rawInput : JSON.stringify(tc.rawInput)).slice(0, 4000)); } catch { /* ignore */ }
      }
    }
    const text = parts.join("\n");
    toolSearchCache.set(it.tools, { sig, text });
    return text;
  }

  function stepSearch(dir: 1 | -1) {
    if (!searchHits.length) return;
    searchIdx = (searchIdx + dir + searchHits.length) % searchHits.length;
    jumpToHit();
  }

  function jumpToHit() {
    const hit = searchHits[searchIdx];
    if (!hit) return;
    // 数据驱动：先把目标纳入渲染窗口（可在任意未加载的历史位置），再精准滚动
    void scrollToItem(hit.id, "center");
  }

  function closeSearch() {
    searchOpen = false;
    searchQuery = "";
    searchHits = [];
    searchIdx = -1;
  }

  // ---------- 执行后动作（回合结束后触发；配置全局生效，存 localStorage） ----------
  let afterAction = $state<AfterActionCfg>(loadAfterAction());
  $effect(() => {
    void app.afterActionRev;
    afterAction = loadAfterAction();
  });

  function saveAfterActionUi() {
    if (afterAction.kind === "popup" && !afterAction.msg.trim()) afterAction.msg = DEFAULT_POPUP_MSG;
    persistAfterAction($state.snapshot(afterAction));
    if (afterAction.kind === "shutdown") toast("warn", t("回合结束后将安排关机（30 秒缓冲，cmd 执行 shutdown /a 可取消）"));
    else if (afterAction.kind === "command" && !afterAction.cmd.trim()) toast("warn", t("请填写要执行的 cmd 命令"));
  }

  // ---------- 输入框右键粘贴 ----------
  let pasteMenu = $state<{ x: number; y: number } | null>(null);
  let pasteRange = { start: 0, end: 0 };
  function onInputContext(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    const ta = e.currentTarget as HTMLTextAreaElement;
    pasteRange = { start: ta.selectionStart, end: ta.selectionEnd };
    pasteMenu = { x: e.clientX, y: e.clientY };
  }
  function b64ToFile(mime: string, b64: string, name: string): File {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return new File([bytes], name, { type: mime });
  }

  async function readClipboardImageFiles(): Promise<File[]> {
    // 直接走后端读取系统剪贴板（有 Win32 格式快路径，文本剪贴板 0 子进程开销；
    // 同时规避 WebView2 中 navigator.clipboard.read() 可能弹权限提示且不支持资源管理器图片文件的问题）
    try {
      const raw = await api.clipboardReadImages();
      if (raw.length) {
        return raw.map(([mime, b64], i) => {
          const ext = mime.split("/")[1]?.replace(/[^a-z0-9]/gi, "") || "png";
          return b64ToFile(mime, b64, `clipboard-${i + 1}.${ext}`);
        });
      }
    } catch {
      /* ignore and fall back to text */
    }
    return [];
  }

  async function pasteIntoInput() {
    const pasteKey = key, range = { ...pasteRange };
    pasteMenu = null;
    try {
      const imgs = await readClipboardImageFiles();
      if (imgs.length) {
        await attachImages(imgs, pasteKey);
        return;
      }
      const text = await api.clipboardReadText();
      if (!text) return;
      const draft = key === pasteKey ? input : (app.drafts[pasteKey] ?? "");
      const start = Math.min(range.start, draft.length), end = Math.min(range.end, draft.length);
      const next = draft.slice(0, start) + text + draft.slice(end);
      app.drafts[pasteKey] = next;
      if (key !== pasteKey) return;
      input = next;
      setTimeout(() => {
        if (key !== pasteKey) return;
        const ta = document.querySelector(".input-row textarea") as HTMLTextAreaElement | null;
        ta?.focus();
        ta?.setSelectionRange(start + text.length, start + text.length);
      }, 0);
    } catch (e) { toast("error", String(e)); }
  }

  // ---------- 发送快捷键（默认 Enter 换行 / Ctrl+Enter 发送，设置可切换） ----------
  $effect(() => {
    void api
      .settingsGet("chat.enter_send")
      .then((v) => (app.enterSend = v === "1"))
      .catch(() => {});
  });

  // ---------- 输入框高度拖拽 ----------
  let composerH = $state(Number(localStorage.getItem("shidrive.composer.h")) || 0);

  function startResize(e: PointerEvent) {
    e.preventDefault();
    const startY = e.clientY;
    const ta = document.querySelector(".input-row textarea") as HTMLElement | null;
    const startH = composerH || ta?.offsetHeight || 84;
    const move = (ev: PointerEvent) => {
      composerH = Math.min(460, Math.max(52, Math.round(startH - (ev.clientY - startY))));
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      localStorage.setItem("shidrive.composer.h", String(composerH));
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  }

  function onSearchKeydown(e: KeyboardEvent) {
    if (e.key === "Enter") {
      e.preventDefault();
      stepSearch(e.shiftKey ? -1 : 1);
    } else if (e.key === "Escape") {
      e.preventDefault();
      closeSearch();
      stickToBottom = true;
    }
  }

  function onKeydown(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
      e.preventDefault();
      openSearch();
      return;
    }
    if (e.key !== "Enter" || e.isComposing) return;
    // 默认：Enter 换行、Ctrl+Enter 发送；可在设置切换为 Enter 发送 / Shift+Enter 换行
    const enterSend = app.enterSend;
    if (enterSend) {
      if (!e.shiftKey && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        void send();
      }
    } else if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      void send();
    }
  }

  // ---------- 图片粘贴 ----------
  // ACP prompt 支持图片内容块：codex-acp 转 data-url，zcode-acp-server
  // 走 base64 附件，两侧均支持，粘贴后随文本一起发送。
  // 多图：粘贴 / 「🖼」选择多张；统一预处理（格式、尺寸、体量），按选择顺序加入。
  // 不支持图片输入的适配器由后端改为落盘并在文本中给出路径。
  async function attachImages(files: File[], targetKey = key) {
    const imgs = files.filter((f) => f.type.startsWith("image/"));
    if (!imgs.length) return;
    const attachmentKey = targetKey;
    const attachmentRevision = app.draftImageRev[attachmentKey] ?? 0;
    const room = MAX_IMAGES - (app.draftImages[attachmentKey]?.length ?? 0);
    if (room <= 0) { toast("warn", t("每条消息最多附带 {n} 张图片", { n: MAX_IMAGES })); return; }
    if (imgs.length > room) toast("warn", t("每条消息最多附带 {n} 张图片，多余的已忽略", { n: MAX_IMAGES }));
    const results = await Promise.allSettled(imgs.slice(0, room).map((f) => prepareImage(f)));
    for (const r of results) {
      if (r.status === "fulfilled") addDraftImage(attachmentKey, r.value, attachmentRevision);
      else toast("error", t(String((r.reason as Error)?.message ?? r.reason)));
    }
  }
  function onPaste(e: ClipboardEvent) {
    let files = Array.from(e.clipboardData?.files ?? []).filter((f) => f.type.startsWith("image/"));
    if (!files.length && e.clipboardData?.items) {
      files = Array.from(e.clipboardData.items)
        .filter((it) => it.kind === "file" && it.type.startsWith("image/"))
        .map((it) => it.getAsFile())
        .filter((f): f is File => !!f);
    }
    if (!files.length) return;
    e.preventDefault();
    void attachImages(files);
  }
  let imagePicker = $state<HTMLInputElement | null>(null);
  function onPickImages(e: Event) {
    const el = e.target as HTMLInputElement;
    const files = Array.from(el.files ?? []);
    el.value = "";
    void attachImages(files);
  }
  function removeImage(i: number) {
    app.draftImages[key]?.splice(i, 1);
  }

  // consume inserted prompts from the 常用提示词 panel
  $effect(() => {
    const p = app.insertPrompt;
    if (!p) return;
    if (app.tab === "chat") {
      input = input ? input + (input.endsWith("\n") ? "" : "\n") + p.text : p.text;
      app.drafts[key] = input;
      app.insertPrompt = null;
    }
  });

  const agentLabel = (a: string) => app.agents.find((x) => x.id === a)?.name ?? a;
</script>

<div class="chat" data-find-scope="chat">
  <div class="session-bar">
    <div class="agents">
      {#each app.agents as a (a.id)}
        <button
          class="agent-tab"
          class:active={app.agent === a.id}
          class:on={app.agentStatus[a.id] === "connected"}
          onclick={() => switchAgent(a.id)}
        >
          <span class="dot {app.agentStatus[a.id] === 'connected' ? 'ok' : ''}"></span>
          {a.name}
        </button>
      {/each}
    </div>
    <div class="session-meta">
      {#if sessionId}
        <span class="badge accent badge-title" title={bindingTitle ?? sessionId}>
          {bindingTitle || t("会话 {id}", { id: sessionId.slice(0, 8) + "…" })}
        </span>
        <button
          class="btn ghost sm"
          title={t("修改会话标题（本地备注）")}
          onclick={async () => {
            if (!ctx) return;
            const titleKey = key, titleContextId = ctx.id, titleAgent = app.agent;
            const newTitle = await promptDialog({ title: t("会话标题"), label: t("标题（本地备注）"), initial: bindingTitle ?? "" });
            if (newTitle === null) return;
            try {
              await api.bindingSetTitle(titleContextId, titleAgent, newTitle);
              app.bindingTitleMap[titleKey] = newTitle;
              toast("ok", t("标题已更新"));
            } catch (e) {
              toast("error", String(e));
            }
          }}
        >✏️</button>
      {:else if loadingHere && app.bindingSession[key] === undefined}
        <span class="badge">{t("读取绑定…")}</span>
      {:else}
        <span class="badge">{t("未绑定会话")}</span>
      {/if}
      {#if app.agent === "antigravity"}
        <div class="agy-pop-wrap">
          <button class="btn sm" onclick={toggleAgyQuota} title={t("查看 Antigravity 账号配额 / 余额")}>📊 {t("配额")}</button>
          {#if agyQuotaOpen}
            <div class="agy-pop">
              <div class="agy-pop-head">
                <strong>📊 {t("Antigravity 账号配额")}</strong>
                <span class="spacer"></span>
                <button class="btn ghost sm" disabled={agyQuotaBusy} onclick={refreshAgyQuota}>{agyQuotaBusy ? t("查询中…") : t("刷新")}</button>
                <button class="btn ghost sm" onclick={() => (agyQuotaOpen = false)}>✕</button>
              </div>
              {#if agyQuotaBusy && !agyQuotaData}
                <div class="agy-pop-dim">{t("查询中…")}</div>
              {:else if agyQuotaData}
                <AgyUsageView
                  data={agyQuotaData}
                  compact
                  onLogin={() => void api.acpAntigravityLogin().catch((e) => toast("error", String(e)))}
                />
              {/if}
            </div>
          {/if}
        </div>
      {/if}
      <button class="btn sm" disabled={streaming || loadingHere || sessionBusy} onclick={() => (app.historyBind = app.agent)} title={t("绑定 / 切换适配器中的历史会话")}>绑定</button>
      <button class="btn sm" disabled={streaming || loadingHere || sessionBusy} onclick={newSession} title={sessionId ? t("新建一个会话并绑定到当前上下文（原会话在 AI 端保留，可用「绑定」切回）") : t("创建新会话")}>
        {t("新会话")}
      </button>
      <button
        class="btn sm"
        title={t("复制共享上下文接入提示词，发送给 Agent 后即可通过 MCP 同步上下文")}
        onclick={() => {
          if (!ctx) return;
          navigator.clipboard
            .writeText(sharedContextPrompt(ctx.id))
            .then(() => toast("ok", t("接入提示词已复制，粘贴发送给 Agent 即可")))
            .catch((e) => toast("error", String(e)));
        }}
      >
        {t("复制接入提示词")}
      </button>
    </div>
  </div>

  <div class="msgs-row">
    <ChatTimeline {items} scroller={listEl} onJump={(id) => void scrollToItem(id, "start")} />
    <!-- 键盘/滚轮/指针监听只用于识别「用户在滚动」（上翻缓冲），不是交互控件 -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div class="msgs" bind:this={listEl} onscroll={onScroll} onwheel={onMsgsWheel} onpointerdown={onMsgsPointerDown} onkeydown={onMsgsKeydown} ontouchmove={noteUserScroll} role="log">
      <div class="msgs-inner" bind:this={msgsInnerEl}>
    {#if loadingHere && items.length === 0}
      <div class="chat-loading">
        <span class="chat-spinner"></span>
        <p class="lt">{t("正在从 {agent} 会话加载历史…", { agent: agentLabel(app.agent) })}</p>
        <p class="ld dim">{t("适配器启动与历史回放可能需要几秒，请稍候")}</p>
      </div>
    {:else}
      {#if items.length === 0}
        <div class="empty">
          <p>{t("{agent} 会话（{context}）", { agent: agentLabel(app.agent), context: ctx?.name ?? "" })}</p>
          <p class="dim">{t("发送第一条消息开始工作。Agent 会读取项目目录并执行任务；")}<br/>{t("权限请求会弹出对话框，工具调用会实时展示。")}</p>
          {#if !sessionId}
            <p class="dim">{t("首次发送时将自动创建并绑定新会话。")}</p>
          {/if}
        </div>
      {/if}
      {#if topPad > 0}
        <div class="win-pad" style="height:{topPad}px"></div>
      {/if}
      {#if olderCount > 0}
        <button class="load-older" onclick={() => loadOlder()}>{t("加载更早的 {count} 条消息", { count: Math.min(CHUNK, olderCount) })}</button>
      {/if}
      {#each shownBlocks as block, bi (block.id)}
        <div id={"msg-" + block.id}>
          {#if block.kind === "user"}
            <MessageItem item={block.item} />
          {:else}
            <AssistantTurn
              items={block.items}
              streaming={streaming && startIdx + bi === blocks.length - 1}
              forceOpen={!!forceOpenTurns[block.id]}
            />
          {/if}
        </div>
      {/each}
      {#if newerHidden > 0}
        <button class="load-older" onclick={() => { endIdx = Math.min(blocks.length, endIdx + CHUNK); if (endIdx - startIdx > MAX_RENDER) startIdx = endIdx - MAX_RENDER; }}>{t("加载更新的 {count} 条消息", { count: Math.min(CHUNK, newerHidden) })}</button>
      {/if}
      {#if botPad > 0}
        <div class="win-pad" style="height:{botPad}px"></div>
      {/if}
      {#if loadingHere}
        <div class="syncing"><span class="chat-spinner sm"></span> {t("正在同步最新历史…")}</div>
      {/if}
      {#if sessionOccupied}
        <div class="session-occupied">⚠ {t("会话可能正被其他客户端使用，当前显示的是本地缓存。切换回来或稍后重试可获取最新内容。")}</div>
      {/if}
      {#if streaming}
        {@const bgCount = app.backgroundSubagents[key] ?? 0}
        <div class="thinking"><span class="dot accent pulse"></span> {bgCount > 0 ? t("{agent} 后台子智能体运行中（{count}）…", { agent: agentLabel(app.agent), count: bgCount }) : t("{agent} 正在工作中…", { agent: agentLabel(app.agent) })}</div>
      {/if}
    {/if}
      </div>
    </div>
  </div>

  <div class="composer">
    <button class="btn ghost sm up up-prev" title={t("定位上一条发出的消息")} onclick={jumpToPrevUserMessage}>↑</button>
    <button class="btn ghost sm up" title={t("回到最新")} onclick={() => { stickToBottom = true; resetFollowPause(); prevJump = null; if (listEl) listEl.scrollTop = listEl.scrollHeight; }}>↓</button>
    {#if pendingImages.length}
      <div class="thumbs">
        {#each pendingImages as img, i}
          <div class="thumb">
            <img src={img.preview} alt={t("待发送图片")} />
            <button class="thumb-x" title={t("移除")} onclick={() => removeImage(i)}>✕</button>
          </div>
        {/each}
      </div>
    {/if}
    {#if searchOpen}
    <div class="chat-search">
      <input placeholder={t("搜索正文…")} bind:value={searchQuery} oninput={runSearch} onkeydown={onSearchKeydown} />
      <span class="count">{searchHits.length ? `${searchIdx + 1}/${searchHits.length}` : searchQuery ? "0/0" : ""}</span>
      <button class="btn ghost sm" title={t("上一个（Shift+Enter）")} onclick={() => stepSearch(-1)}>↑</button>
      <button class="btn ghost sm" title={t("下一个（Enter）")} onclick={() => stepSearch(1)}>↓</button>
      <button class="btn ghost sm" title={t("关闭（Esc）")} onclick={closeSearch}>✕</button>
    </div>
  {/if}

  <div class="cfg-bar">
      <label class="cfg">
        <span class="cfg-label" title={t("回合结束（完成/中断）后自动执行")}>⚙ {t("执行后动作")}</span>
        <select class="cfg-select" value={afterAction.kind} onchange={(e) => { afterAction.kind = (e.target as HTMLSelectElement).value as AfterActionKind; saveAfterActionUi(); }}>
          <option value="sound">{t("声音提示")}</option>
          <option value="popup">{t("弹窗提醒")}</option>
          <option value="shutdown">{t("关机")}</option>
          <option value="command">{t("执行命令")}</option>
        </select>
      </label>
      {#if afterAction.kind === "command"}
        <input
          class="cfg-cmd"
          placeholder={t("回合结束后执行的 cmd 命令，如 build.bat")}
          bind:value={afterAction.cmd}
          onchange={saveAfterActionUi}
          onkeydown={(e) => { if (e.key === "Enter") { e.preventDefault(); saveAfterActionUi(); } }}
        />
      {:else if afterAction.kind === "popup"}
        <input
          class="cfg-cmd"
          placeholder={t("标题:内容，如 {p0}", { p0: DEFAULT_POPUP_MSG })}
          title={t("回合结束后弹出系统通知（第一个冒号前为标题）；点击通知回到该会话")}
          bind:value={afterAction.msg}
          onchange={saveAfterActionUi}
          onkeydown={(e) => { if (e.key === "Enter") { e.preventDefault(); saveAfterActionUi(); } }}
        />
      {/if}
      {#each cfgItems as c (c.id)}
          <label class="cfg">
            <span class="cfg-label">{c.label}</span>
            <select class="cfg-select" disabled={sessionBusy || loadingHere || c.placeholder} title={c.placeholder ? t("连接后加载模型列表") : undefined} value={c.value} onchange={(e) => setCfg(c.id, (e.target as HTMLSelectElement).value)}>
              {#each c.options as o (o.value)}
                <option value={o.value}>{o.name}</option>
              {/each}
            </select>
          </label>
        {/each}
      <button class="btn ghost sm sched-btn cfg-sched" class:on={schedOpen} title={t("定时发送：到点自动发送输入框里的文字（回答中会等本回合结束）")} disabled={!ctx} onclick={openSched}>⏰ {t("定时")}</button>
      </div>
    <div class="grow-handle" title={t("拖拽调整输入框高度")} onpointerdown={startResize}><span></span></div>
    {#if mySched.length}
      <div class="sched-list">
        {#each mySched as s (s.id)}
          <div class="sched-item" class:missed={s.status === "missed" || s.status === "failed"}>
            <span class="sched-time">⏰ {fmtAt(s.at)}</span>
            {#if s.note}<span class="sched-note">{s.note}</span>{/if}
            <span class="sched-text" title={s.text}>{s.text}</span>
            <button class="btn ghost sm" title={t("现在就发送这条")} onclick={() => sendScheduledNow(s.id)}>{t("立即发送")}</button>
            <button class="btn ghost sm" onclick={() => cancelScheduledSend(s.id)}>{t("取消")}</button>
          </div>
        {/each}
      </div>
    {/if}
    {#if schedOpen}
      <div class="sched-bar">
        <span>⏰ {t("定时发送")}</span>
        <input class="input sm" type="datetime-local" bind:value={schedAt} />
        <button class="btn ghost sm" onclick={() => schedPlus(10)}>+10{t("分钟")}</button>
        <button class="btn ghost sm" onclick={() => schedPlus(30)}>+30{t("分钟")}</button>
        <button class="btn ghost sm" onclick={() => schedPlus(60)}>+1{t("小时")}</button>
        <span class="spacer"></span>
        <button class="btn primary sm" disabled={!input.trim() || !ctx} onclick={scheduleSend}>{t("确定定时")}</button>
        <button class="btn ghost sm" onclick={() => (schedOpen = false)}>{t("取消")}</button>
      </div>
    {/if}
    <div class="input-row">
    <textarea
      rows="3"
      style={composerH ? `height:${composerH}px` : ""}
      placeholder={t("给 {agent} 下达任务…（{shortcut}，可粘贴图片）", { agent: agentLabel(app.agent), shortcut: app.enterSend ? t("Enter 发送，Shift+Enter 换行") : t("Enter 换行，Ctrl+Enter 发送") })}
      value={input}
      oninput={(e) => {
        input = (e.target as HTMLTextAreaElement).value;
        app.drafts[key] = input; // 未发送草稿按会话保留
      }}
      onkeydown={onKeydown}
      onpaste={onPaste}
      oncontextmenu={onInputContext}
    ></textarea>
    <input class="img-picker" type="file" accept="image/png,image/jpeg,image/webp,image/gif,image/bmp" multiple bind:this={imagePicker} onchange={onPickImages} />
    <button class="btn ghost sched-btn img-btn" title={t("添加图片（可多选，最多 {n} 张）", { n: MAX_IMAGES })} aria-label={t("添加图片")} disabled={!ctx} onclick={() => imagePicker?.click()}><Icon name="plus" size={16} /></button>
    <div class="send-col">
      {#if streaming}
        <button class="btn danger" onclick={stop}>■ {t("停止")}</button>
      {:else}
        <button class="btn primary" disabled={(!input.trim() && !pendingImages.length) || sending || loadingHere || sessionBusy || !ctx} onclick={send}>{t("发送")} ➤</button>
      {/if}
    </div>
    </div>
  </div>
</div>
  {#if pasteMenu}
    <ContextMenu x={pasteMenu.x} y={pasteMenu.y} items={[{ label: "📋 粘贴", run: () => void pasteIntoInput() }]} onclose={() => (pasteMenu = null)} />
  {/if}

<style>
  .chat {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
  }
  .session-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 16px;
    border-bottom: 1px solid var(--border-soft);
    flex-wrap: wrap;
  }
  .agents {
    display: flex;
    gap: 6px;
  }
  .agent-tab {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 5px 14px;
    border-radius: 99px;
    border: 1px solid var(--border);
    color: var(--text-dim);
  }
  .agent-tab:hover {
    background: var(--bg-elev);
  }
  .agent-tab.active {
    background: var(--bg-elev2);
    color: var(--text);
    border-color: var(--accent);
    font-weight: 600;
  }
  .session-meta {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .mode {
    font-size: 0.86em;
  }
  .msgs-row {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .msgs {
    flex: 1;
    overflow-y: auto;
    overflow-anchor: none;
    padding: 18px 0;
    min-height: 0;
  }
  .msgs-inner {
    display: flex;
    flex-direction: column;
    min-height: 100%;
  }
  .msgs .dim {
    font-size: 0.88em;
  }
  .thinking {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--text-faint);
    padding: 4px 24px;
    font-size: 0.88em;
  }
  .chat-loading {
    flex: 1;
    align-self: center;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
    padding: 60px 20px;
    color: var(--text-dim);
  }
  .chat-loading .lt {
    color: var(--text);
    font-weight: 600;
  }
  .chat-loading .ld {
    font-size: 0.85em;
  }
  .session-occupied { padding: 10px 16px; margin: 4px 0; background: rgba(240,170,40,.1); border: 1px solid rgba(240,170,40,.3); border-radius: 8px; font-size: .84em; color: #b57e17; }
  .syncing {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--text-faint);
    padding: 6px 24px;
    font-size: 0.84em;
  }
  .chat-spinner {
    width: 22px;
    height: 22px;
    flex: none;
    border-radius: 50%;
    border: 2.5px solid var(--border);
    border-top-color: var(--accent);
    animation: spin 0.8s linear infinite;
  }
  .chat-spinner.sm {
    width: 14px;
    height: 14px;
    border-width: 2px;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .win-pad { flex: none; }
  /* 已使用有界滑窗（MAX_RENDER）控制 DOM 数量；不再对窗口内消息套 content-visibility:auto，
     避免与 overflow-anchor:none 叠加导致上翻滚过高度 >120px 的消息时视口剧烈漂移跳动 */
  .chat-search {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 16px;
    border-top: 1px solid var(--border-soft);
    background: var(--bg-panel);
  }
  .chat-search input {
    width: 260px;
  }
  .chat-search .count {
    color: var(--text-faint);
    font-size: 0.84em;
    min-width: 48px;
    text-align: center;
  }
  :global(.msgs-inner > .flash) {
    animation: search-flash 1.6s ease;
  }
  @keyframes search-flash {
    0%, 60% {
      background: color-mix(in srgb, var(--warn) 22%, transparent);
    }
    100% {
      background: transparent;
    }
  }
  .cfg-cmd {
    min-width: 220px;
    max-width: 380px;
    height: 26px;
    border: 1px solid var(--border-soft);
    border-radius: 6px;
    background: var(--bg-panel);
    color: var(--text);
    padding: 0 8px;
    font-family: var(--mono);
    font-size: 0.82em;
  }
  .cfg-bar {
    display: flex;
    gap: 6px 16px;
    padding: 7px 12px 6px;
    border-bottom: 1px solid var(--border-soft);
    flex-wrap: wrap;
    align-items: center;
  }
  .cfg {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 0.84em;
    color: var(--text-dim);
  }
  .cfg-label {
    color: var(--text-faint);
    letter-spacing: 0.02em;
    white-space: nowrap;
  }
  .badge-title {
    max-width: 260px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cfg-select {
    padding: 5px 26px 5px 10px;
    font-size: 0.9em;
    border-radius: 8px;
    border: 1px solid var(--border);
    background-color: var(--bg-panel);
    font-weight: 600;
    appearance: none;
    background-image: url("data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' width='11' height='11' viewBox='0 0 24 24' fill='none' stroke='%239ba3b8' stroke-width='2.4' stroke-linecap='round'><path d='M6 9l6 6 6-6'/></svg>");
    background-repeat: no-repeat;
    background-position: right 8px center;
    cursor: pointer;
    max-width: 240px;
  }
  .cfg-select:hover {
    border-color: var(--accent);
  }
  .img-picker { display: none; }
  .thumbs {
    position: absolute;
    left: 12px;
    bottom: calc(100% + 8px);
    display: flex;
    gap: 8px;
    padding: 6px;
    background: var(--bg-panel);
    border: 1px solid var(--border-soft);
    border-radius: 10px;
    box-shadow: var(--shadow);
    z-index: 5;
  }
  .thumb {
    position: relative;
    width: 52px;
    height: 52px;
  }
  .thumb img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    border-radius: 6px;
    display: block;
  }
  .thumb-x {
    position: absolute;
    top: -7px;
    right: -7px;
    width: 18px;
    height: 18px;
    border-radius: 50%;
    border: 1px solid var(--border);
    background: var(--bg-panel);
    color: var(--text-dim);
    font-size: 10px;
    line-height: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
  }
  .thumb-x:hover {
    color: var(--danger);
    border-color: var(--danger);
  }
  /* 输入面板：配置条与输入框一体（同一圆角面板，配置条贴在输入区上沿） */
  .composer {
    display: flex;
    flex-direction: column;
    margin: 8px 14px 12px;
    border: 1px solid var(--border-soft);
    border-radius: calc(var(--radius) + 2px);
    background: var(--bg-panel);
    position: relative;
  }
  .composer:focus-within {
    border-color: color-mix(in srgb, var(--accent) 55%, var(--border-soft));
  }
  .sched-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px 12px 0;
  }
  .sched-item {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--text-dim);
    min-width: 0;
  }
  .sched-item.missed .sched-time,
  .sched-item.missed .sched-note {
    color: var(--warn);
  }
  .sched-time {
    flex: none;
    font-family: var(--mono);
  }
  .sched-note {
    flex: none;
    color: var(--text-faint);
  }
  .sched-text {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text);
  }
  .sched-bar {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    padding: 6px 12px 0;
    font-size: 12px;
    color: var(--text-dim);
  }
  .sched-bar .spacer {
    flex: 1;
  }
  .sched-btn.on {
    color: var(--accent);
  }
  .send-col {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 6px;
  }
  .cfg-sched {
    margin-left: auto;
  }
  .img-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
  .input-row {
    display: flex;
    align-items: flex-end;
    gap: 10px;
    padding: 8px 12px 10px;
  }
  .input-row textarea {
    flex: 1;
    max-height: 460px;
    background: transparent;
    border: none;
    padding: 6px 4px;
    resize: none;
  }
  .grow-handle {
    height: 8px;
    cursor: ns-resize;
    display: flex;
    align-items: center;
    justify-content: center;
    flex: none;
    touch-action: none;
  }
  .grow-handle span {
    width: 42px;
    height: 3px;
    border-radius: 2px;
    background: var(--border);
  }
  .grow-handle:hover span {
    background: var(--text-faint);
  }
  .up {
    position: absolute;
    right: 14px;
    bottom: calc(100% + 8px);
    background: var(--bg-panel);
    border: 1px solid var(--border);
  }
  .up-prev {
    bottom: calc(100% + 40px);
  }
  .load-older {
    margin: 10px auto 4px;
    display: block;
    padding: 5px 14px;
    font-size: 0.82em;
    color: var(--text-dim);
    background: var(--bg-elev);
    border: 1px solid var(--border-soft);
    border-radius: 999px;
  }
  .load-older:hover { color: var(--accent); border-color: var(--accent); }
  .agy-pop-wrap { position: relative; }
  .agy-pop {
    position: absolute;
    top: calc(100% + 6px);
    right: 0;
    z-index: 80;
    width: 316px;
    max-width: min(316px, 86vw);
    overflow: hidden;
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    box-shadow: var(--shadow);
    padding: 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .agy-pop-head { display: flex; align-items: center; gap: 6px; font-size: 0.84em; }
  .agy-pop-dim { color: var(--text-faint); font-size: 0.8em; }
</style>
