<script lang="ts">
  import { t } from "../i18n";
  // Collapsible file preview/editor pane. Save is debounced.
  import { onDestroy, tick, untrack } from "svelte";
  import { app, toast, openEditor } from "../state.svelte";
  import { api } from "../ipc";
  import Icon from "./Icon.svelte";
  import { LANG_LABEL, highlightToBlocks, langForPath, langLoaded, loadLang, loadLangDeep } from "../highlight";
  import { md } from "../markdown";

  const ed = $derived(app.editor!);
  type SaveSnap = { path: string; content: string; eol: "\r\n" | "\n" };
  const pendingTimers = new Map<string, { timer: ReturnType<typeof setTimeout>; snap: SaveSnap }>();
  const writeChains = new Map<string, Promise<void>>();

  function applyEol(text: string, eol: "\r\n" | "\n"): string {
    return eol === "\r\n" ? text.replace(/\r?\n/g, "\r\n") : text.replace(/\r\n/g, "\n");
  }

  function commitSave(snap: SaveSnap) {
    const prev = writeChains.get(snap.path) ?? Promise.resolve();
    const next = prev
      .catch(() => {})
      .then(async () => {
        try {
          await api.fsWrite(snap.path, applyEol(snap.content, snap.eol));
          if (
            app.editor?.path === snap.path &&
            app.editor.content === snap.content &&
            app.editor.eol === snap.eol &&
            !pendingTimers.has(snap.path)
          ) {
            app.editor.dirty = false;
          }
        } catch (e) {
          toast("error", String(e));
        }
      })
      .finally(() => {
        if (writeChains.get(snap.path) === next) writeChains.delete(snap.path);
      });
    writeChains.set(snap.path, next);
  }

  function flushPendingSaves() {
    for (const [path, entry] of pendingTimers) {
      clearTimeout(entry.timer);
      pendingTimers.delete(path);
      commitSave(entry.snap);
    }
  }

  function queueSave() {
    if (!app.editor) return;
    app.editor.dirty = true;
    // snapshot at queue time: per-path debounce + serialized writes ensure fast
    // file switches never cancel an older file's pending write or reorder writes
    const snap: SaveSnap = { path: app.editor.path, content: app.editor.content, eol: app.editor.eol };
    const existing = pendingTimers.get(snap.path);
    if (existing) clearTimeout(existing.timer);
    const timer = setTimeout(() => {
      pendingTimers.delete(snap.path);
      commitSave(snap);
    }, 500);
    pendingTimers.set(snap.path, { timer, snap });
  }

  onDestroy(() => {
    flushPendingSaves();
  });

  function toggleEol() {
    if (!app.editor || app.editor.binary) return;
    app.editor.eol = app.editor.eol === "\r\n" ? "\n" : "\r\n";
    queueSave();
  }

  // ================= 图片预览 =================
  const RASTER_IMG_RE = /\.(png|jpe?g|gif|webp|bmp|ico|avif)$/i;
  const isRasterImage = $derived(!!ed && ed.binary && RASTER_IMG_RE.test(ed.path));
  const isSvg = $derived(!!ed && !ed.binary && /\.svg$/i.test(ed.path));
  let svgPreview = $state(true);
  const showImage = $derived(isRasterImage || (isSvg && svgPreview));

  let imgUrl = $state("");
  let imgSize = $state(0);
  let imgDim = $state<{ w: number; h: number } | null>(null);
  let imgErr = $state("");
  let imgLoading = $state(false);
  let imgZoom = $state<number | "fit">("fit");

  function fmtBytes(n: number): string {
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / (1024 * 1024)).toFixed(2)} MB`;
  }

  function b64ToBlobUrl(mime: string, b64: string): string {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return URL.createObjectURL(new Blob([bytes], { type: mime }));
  }

  $effect(() => {
    const path = ed?.path ?? "";
    const active = showImage;
    const svgText = isSvg ? ed?.content ?? "" : "";
    let cancelled = false;
    let createdUrl = "";

    imgDim = null;
    imgErr = "";
    imgZoom = "fit";

    if (!active || !path) {
      imgUrl = "";
      imgSize = 0;
      imgLoading = false;
      return;
    }

    if (isSvg) {
      const blob = new Blob([svgText], { type: "image/svg+xml" });
      createdUrl = URL.createObjectURL(blob);
      imgUrl = createdUrl;
      imgSize = blob.size;
      imgLoading = false;
    } else {
      imgUrl = "";
      imgSize = 0;
      imgLoading = true;
      void api
        .fsReadImage(path)
        .then(([mime, b64, size]) => {
          if (cancelled) return;
          createdUrl = b64ToBlobUrl(mime, b64);
          imgUrl = createdUrl;
          imgSize = size;
          imgLoading = false;
        })
        .catch((e) => {
          if (cancelled) return;
          imgErr = String(e);
          imgLoading = false;
        });
    }

    return () => {
      cancelled = true;
      if (createdUrl) URL.revokeObjectURL(createdUrl);
    };
  });

  function stepImgZoom(dir: 1 | -1) {
    const curZ = imgZoom === "fit" ? 1 : imgZoom;
    const nextZ = dir > 0 ? Math.min(8, +(curZ * 1.25).toFixed(2)) : Math.max(0.1, +(curZ / 1.25).toFixed(2));
    imgZoom = nextZ;
  }

  // ================= Markdown 预览 =================
  const MD_EXT_RE = /\.(md|markdown|mdx)$/i;
  const isMarkdown = $derived(!!ed && !ed.binary && MD_EXT_RE.test(ed.path));
  let mdPreview = $state(!!app.editor && !app.editor.binary && MD_EXT_RE.test(app.editor.path));
  const previewHtml = $derived(isMarkdown && mdPreview ? md(ed.content) : "");

  /** 文档里的相对链接以「这篇文档所在目录」为基准（而不是进程工作目录） */
  function resolveDocLink(target: string): string {
    // 绝对形式原样返回：网址、盘符路径、UNC
    if (/^[a-z][a-z\d+.-]*:\/\//i.test(target) || /^[a-z]:[\\/]/i.test(target) || target.startsWith("\\\\")) return target;
    const sep = ed.path.includes("\\") && !ed.path.includes("/") ? "\\" : "/";
    const parts = ed.path.split(/[\\/]/);
    parts.pop();
    const out: string[] = parts;
    const pieces = target.split(/[\\/]/);
    const rooted = /^[\\/]/.test(target);
    if (rooted) {
      // 以 / 开头：相对盘符根（C:\a\b.md + /c.md → C:\c.md）；无盘符时是 POSIX 根，保留开头的 /
      if (/^[a-z]:$/i.test(out[0] ?? "")) out.length = 1;
      else if (sep === "/") { out.length = 0; out.push(""); }
      else out.length = 0;
    }
    for (const piece of pieces) {
      if (!piece || piece === ".") continue;
      if (piece === "..") { if (out.length && out[out.length - 1] !== "..") out.pop(); continue; }
      out.push(piece);
    }
    return out.join(sep);
  }

  async function onPreviewClick(e: MouseEvent) {
    const a = (e.target as Element).closest("a, .md-file");
    if (!a) return;
    e.preventDefault();
    const raw = a.getAttribute("data-path") ?? a.getAttribute("href") ?? "";
    const hashAt = raw.indexOf("#");
    const target = hashAt > 0 ? raw.slice(0, hashAt) : raw;
    if (!target) return;
    if (/^https?:\/\//i.test(target)) { void api.fsOpenDefault(target).catch((err) => toast("error", String(err))); return; }
    const path = resolveDocLink(target);
    try {
      // 文档里的链接就在编辑器里打开（和搜索结果跳转一致）；非文本且非图片再交给系统
      if (app.editor?.path === path) { app.editor.collapsed = false; return; }
      const [content, binary] = await api.fsRead(path);
      if (binary && !RASTER_IMG_RE.test(path)) { void api.fsOpenDefault(path).catch(() => {}); return; }
      openEditor(path, content, binary);
    } catch (err) {
      toast("error", String(err));
    }
  }

  // ================= 行号槽 =================
  let gutterEl: HTMLDivElement | undefined = $state();
  const lineCount = $derived.by(() => {
    const s = ed?.content ?? "";
    let n = 1;
    for (let i = 0; i < s.length; i++) if (s.charCodeAt(i) === 10) n++;
    return n;
  });
  const lineNums = $derived.by(() => {
    const parts: string[] = [];
    for (let i = 1; i <= lineCount; i++) parts.push(String(i));
    return parts.join("\n");
  });
  const gutterCh = $derived(Math.max(3, String(lineCount).length));

  function relPath(p: string): string {
    const projRoot = app.projects.find((x) => x.id === app.projectId)?.root_path ?? "";
    return projRoot && p.startsWith(projRoot) ? p.slice(projRoot.length + 1) : p;
  }

  function collapse() {
    if (app.editor) app.editor.collapsed = true;
  }

  // ================= Ctrl+F 查找 =================
  // 轻量实现：不引入编辑器库。textarea 背后叠一层与之逐像素对齐的「镜像」div
  // （同字体/内边距/换行规则，随 textarea 同步滚动），在镜像里用 <mark> 标出所有命中；
  // textarea 背景透明，文字照常可编辑。当前命中项的像素位置也直接从镜像里取，用来滚动定位。
  //
  // Ctrl+F 归属：主会话在 window 上监听 Ctrl+F。这里在编辑器根节点上先处理并
  // stopPropagation，所以焦点在编辑器内（含点击工具栏空白处，根节点 tabindex=-1 可聚焦）
  // 时打开的是文件查找；焦点在会话区时仍是会话搜索。
  const MAX_HITS = 5000;
  let taEl: HTMLTextAreaElement | undefined = $state();
  let mirrorEl: HTMLDivElement | undefined = $state();
  let findInput: HTMLInputElement | undefined = $state();
  let findOpen = $state(false);
  let query = $state("");
  let caseSensitive = $state(false);
  let cur = $state(-1);

  // 性能：镜像要把全文再排版一遍，大文件上每次重建有几百毫秒。所以
  //  - 编辑内容时先隐藏镜像（stale），停手 EDIT_DEBOUNCE 后再按新内容重建——打字不逐键卡顿；
  //  - 查找词输入对大文件（> BIG_TEXT 字符）防抖；
  //  - 上一个/下一个只切换 class + 读已排版位置，不重建，任何大小都即时。
  const EDIT_DEBOUNCE = 250;
  const BIG_TEXT = 300_000;
  let findText = $state(""); // 参与查找的文本快照（与 textarea 内容一致时 stale=false）
  let stale = $state(false);
  let appliedQuery = $state("");
  let editTimer: ReturnType<typeof setTimeout> | null = null;
  let queryTimer: ReturnType<typeof setTimeout> | null = null;
  function syncFindText() {
    if (editTimer) clearTimeout(editTimer);
    editTimer = null;
    findText = !ed || ed.binary ? "" : ed.content;
    stale = false;
  }
  // 内容变化：查找打开时标记过期并防抖重建（打开/切换文件时立即同步）
  let lastSyncedPath = "";
  $effect(() => {
    const content = ed?.content ?? "";
    const path = ed?.path ?? "";
    if (!findOpen) return;
    if (path !== lastSyncedPath || !findText) {
      lastSyncedPath = path;
      syncFindText();
      return;
    }
    if (content === findText) return;
    stale = true;
    if (editTimer) clearTimeout(editTimer);
    editTimer = setTimeout(syncFindText, EDIT_DEBOUNCE);
  });
  // 查找词：小文件即时生效，大文件防抖
  $effect(() => {
    const q = query;
    if (queryTimer) clearTimeout(queryTimer);
    if (!q || (ed?.content.length ?? 0) < BIG_TEXT) {
      appliedQuery = q;
      return;
    }
    queryTimer = setTimeout(() => (appliedQuery = q), EDIT_DEBOUNCE);
  });

  const escRe = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const escHtml = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

  const findRe = $derived(findOpen && appliedQuery ? new RegExp(escRe(appliedQuery), caseSensitive ? "g" : "gi") : null);
  // 所有命中的起止位置（正则逐个扫描，偏移与原文严格一致；超过上限只标前 MAX_HITS 个）
  const hits = $derived.by(() => {
    const re = findRe;
    const text = findText;
    const out: { s: number; e: number }[] = [];
    if (!re || !text) return { list: out, more: false };
    re.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = re.exec(text))) {
      out.push({ s: m.index, e: m.index + m[0].length });
      if (out.length >= MAX_HITS) return { list: out, more: true };
    }
    return { list: out, more: false };
  });
  // 镜像 HTML：只在有命中时生成（没有命中就不渲染镜像，零开销）
  const mirrorHtml = $derived.by(() => {
    const list = hits.list;
    if (!list.length) return "";
    const text = findText;
    let out = "";
    let pos = 0;
    for (let i = 0; i < list.length; i++) {
      const h = list[i];
      out += escHtml(text.slice(pos, h.s)) + `<mark data-i="${i}">` + escHtml(text.slice(h.s, h.e)) + "</mark>";
      pos = h.e;
    }
    // 文本以换行结尾时 textarea 会多显示一个空行，而 div 不会：补一个空格撑出这一行
    return out + escHtml(text.slice(pos)) + (text.endsWith("\n") ? " " : "");
  });
  const curShown = $derived(cur >= 0 && cur < hits.list.length ? cur : -1);

  // 镜像的排版必须与 textarea 完全一致（全局样式/皮肤可能改字体），直接拷贝计算样式
  const MIRROR_PROPS = [
    "fontFamily", "fontSize", "fontWeight", "fontStyle", "lineHeight", "letterSpacing", "wordSpacing",
    "tabSize", "textIndent", "textTransform", "whiteSpace", "wordBreak", "overflowWrap",
    "paddingTop", "paddingRight", "paddingBottom", "paddingLeft",
    "borderTopWidth", "borderRightWidth", "borderBottomWidth", "borderLeftWidth", "boxSizing",
  ] as const;
  // 查找镜像（<mark>）与着色层（彩色文字）共用同一套对齐逻辑
  // 1) 将 line-height 锁定为整数 px，消除长文件下非整数行高累计亚像素偏移；
  // 2) 同步扣除 textarea 横/纵向滚动条占用，避免滚到底部/右侧时下层被提前截断（错位 ~9px）。
  let lastSbH = -1;
  let lastSbW = -1;
  function syncMirrorStyle() {
    if (!taEl) return;
    taEl.style.lineHeight = "";
    const rawCs = getComputedStyle(taEl);
    const fs = parseFloat(rawCs.fontSize) || 12;
    const intLh = `${Math.max(14, Math.round(fs * 1.6))}px`;
    taEl.style.lineHeight = intLh;
    const cs = getComputedStyle(taEl);
    const sbH = Math.max(0, taEl.offsetHeight - taEl.clientHeight);
    const sbW = Math.max(0, taEl.offsetWidth - taEl.clientWidth);
    lastSbH = sbH;
    lastSbW = sbW;
    const padB = (parseFloat(cs.paddingBottom) || 0) + sbH;
    const padR = (parseFloat(cs.paddingRight) || 0) + sbW;
    for (const el of [mirrorEl, hlEl]) {
      if (!el) continue;
      for (const k of MIRROR_PROPS) (el.style as unknown as Record<string, string>)[k] = cs[k] as string;
      el.style.lineHeight = intLh;
      el.style.paddingBottom = `${padB}px`;
      el.style.paddingRight = `${padR}px`;
      el.style.borderStyle = "solid";
      el.style.borderColor = "transparent";
    }
    if (gutterEl) {
      gutterEl.style.fontFamily = cs.fontFamily;
      gutterEl.style.fontSize = cs.fontSize;
      gutterEl.style.lineHeight = intLh;
      gutterEl.style.paddingTop = cs.paddingTop;
      gutterEl.style.paddingBottom = `${padB + 16}px`;
    }
    syncScroll();
  }
  $effect(() => {
    const el = taEl;
    if (!el) return;
    syncMirrorStyle();
    const ro = new ResizeObserver(() => syncMirrorStyle());
    ro.observe(el);
    return () => ro.disconnect();
  });
  function syncScroll() {
    if (!taEl) return;
    const sbH = Math.max(0, taEl.offsetHeight - taEl.clientHeight);
    const sbW = Math.max(0, taEl.offsetWidth - taEl.clientWidth);
    if (sbH !== lastSbH || sbW !== lastSbW) {
      syncMirrorStyle();
      return;
    }
    for (const el of [mirrorEl, hlEl]) {
      if (!el) continue;
      el.scrollTop = taEl.scrollTop;
      el.scrollLeft = taEl.scrollLeft;
    }
    if (gutterEl) gutterEl.scrollTop = taEl.scrollTop;
  }
  // 镜像出现/内容变化后：对齐样式与滚动，并重新标出当前项
  // 注意要等 tick()：{@html} 的 DOM 替换可能晚于本 effect，先标上的 .cur 会被新 HTML 整个冲掉
  function applyCur() {
    if (!mirrorEl) return;
    syncMirrorStyle();
    mirrorEl.querySelector("mark.cur")?.classList.remove("cur");
    const i = curShown;
    if (i >= 0) mirrorEl.querySelector(`mark[data-i="${i}"]`)?.classList.add("cur");
  }
  $effect(() => {
    void mirrorHtml;
    void curShown;
    if (!mirrorEl) return;
    void tick().then(applyCur);
  });

  /** 把第 i 个命中滚动到可视区域，并在 textarea 里选中它（关闭查找后光标就停在那里） */
  async function reveal(i: number) {
    if (stale) return; // 位置基于旧文本：等重建后再定位
    const h = hits.list[i];
    if (!h || !taEl) return;
    taEl.setSelectionRange(h.s, h.e);
    await tick();
    const m = mirrorEl?.querySelector<HTMLElement>(`mark[data-i="${i}"]`);
    if (!m || !taEl) return;
    const top = m.offsetTop;
    const view = taEl.clientHeight;
    const margin = Math.min(80, view / 4);
    if (top < taEl.scrollTop + margin || top + m.offsetHeight > taEl.scrollTop + view - margin) {
      taEl.scrollTop = Math.max(0, top - view / 3);
      syncScroll();
    }
    const left = m.offsetLeft;
    if (left < taEl.scrollLeft || left > taEl.scrollLeft + taEl.clientWidth - 40) {
      taEl.scrollLeft = Math.max(0, left - taEl.clientWidth / 2);
      syncScroll();
    }
  }

  // ================= 全局搜索跳转 =================
  // SearchPanel 打开文件后写入 app.editorJump：按「行(1起)+列(UTF-16)」换算成 textarea 偏移，
  // 选中匹配并滚动到可视区域。像素位置用一个与 textarea 同排版的临时 div 测量（换行规则一致）。
  let lastJumpSeq = -1;
  function measureTop(offset: number): number {
    if (!taEl) return 0;
    const cs = getComputedStyle(taEl);
    const div = document.createElement("div");
    for (const k of MIRROR_PROPS) (div.style as unknown as Record<string, string>)[k] = cs[k] as string;
    div.style.position = "absolute";
    div.style.visibility = "hidden";
    div.style.left = "-99999px";
    div.style.top = "0";
    div.style.width = taEl.clientWidth + "px";
    div.style.borderStyle = "solid";
    div.style.borderColor = "transparent";
    div.textContent = taEl.value.slice(0, offset);
    const mk = document.createElement("span");
    mk.textContent = "\u200b";
    div.appendChild(mk);
    document.body.appendChild(div);
    const top = mk.offsetTop;
    div.remove();
    return top;
  }
  $effect(() => {
    const j = app.editorJump;
    const path = ed?.path;
    if (!j || j.path !== path || j.seq === lastJumpSeq) return;
    if (mdPreview) {
      mdPreview = false;
      return; // 等待切回编辑态后再由本 effect 执行定位
    }
    const el = taEl;
    if (!el) return;
    lastJumpSeq = j.seq;
    void tick().then(() => {
      if (!taEl) return;
      const text = taEl.value;
      let off = 0;
      for (let ln = 1; ln < j.line; ln++) {
        const nx = text.indexOf("\n", off);
        if (nx < 0) break;
        off = nx + 1;
      }
      const lineEnd = text.indexOf("\n", off);
      const maxCol = (lineEnd < 0 ? text.length : lineEnd) - off;
      const s = off + Math.min(Math.max(0, j.col), maxCol);
      const e = Math.min(text.length, s + Math.max(0, j.len));
      taEl.focus({ preventScroll: true });
      taEl.setSelectionRange(s, e);
      const top = measureTop(s);
      taEl.scrollTop = Math.max(0, top - taEl.clientHeight / 3);
      taEl.scrollLeft = 0;
      syncScroll();
    });
  });

  // 查询/选项/文件变化：从光标处向后找第一个命中（与常见编辑器一致）；
  // 编辑内容本身不触发跳转，只刷新高亮
  let lastFindKey = "";
  $effect(() => {
    const key = `${findRe?.source ?? ""}\u0000${caseSensitive}\u0000${ed?.path ?? ""}`;
    const list = hits.list;
    if (key === lastFindKey) return;
    lastFindKey = key;
    if (!list.length) {
      cur = -1;
      return;
    }
    const caret = taEl ? Math.min(taEl.selectionStart, taEl.selectionEnd) : 0;
    let i = list.findIndex((h) => h.s >= caret);
    if (i < 0) i = 0;
    cur = i;
    void reveal(i);
  });

  async function step(dir: 1 | -1) {
    if (stale) {
      syncFindText(); // 正在编辑中按了 Enter/F3：先按最新内容重建
      await tick();
    }
    const n = hits.list.length;
    if (!n) return;
    cur = ((curShown < 0 ? (dir > 0 ? -1 : 0) : curShown) + dir + n) % n;
    void reveal(cur);
  }

  async function openFind() {
    if (!ed || ed.binary) return;
    // 预览态下没有源码文本框可定位：先切回源码（Markdown 预览 / SVG 图片预览）
    let switched = false;
    if (mdPreview) { mdPreview = false; switched = true; }
    if (isSvg && svgPreview) { svgPreview = false; switched = true; }
    if (switched) await tick();
    // 选中了单行短文本：作为查找词（与 VS Code 一致）
    if (taEl && document.activeElement === taEl) {
      const sel = taEl.value.slice(taEl.selectionStart, taEl.selectionEnd);
      if (sel && sel.length <= 200 && !sel.includes("\n")) {
        lastFindKey = ""; // 查找词相同也重新定位
        query = sel;
        taEl.setSelectionRange(taEl.selectionStart, taEl.selectionStart); // 从选区起点开始找
      }
    }
    findOpen = true;
    appliedQuery = query; // 重新打开时不等防抖
    syncFindText();
    lastSyncedPath = ed.path;
    await tick();
    findInput?.focus();
    findInput?.select();
  }

  function closeFind(focusEditor = true) {
    findOpen = false;
    findText = ""; // 释放快照（大文件时是一整份副本）
    stale = false;
    cur = -1;
    lastFindKey = "";
    if (focusEditor && taEl) {
      const keep = { s: taEl.selectionStart, e: taEl.selectionEnd, top: taEl.scrollTop };
      taEl.focus();
      // 聚焦可能让浏览器把视口滚到光标处之外的位置：还原到查找时的视口
      taEl.setSelectionRange(keep.s, keep.e);
      taEl.scrollTop = keep.top;
    }
  }

  function onRootKeydown(e: KeyboardEvent) {
    const mod = e.ctrlKey || e.metaKey;
    if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "f") {
      e.preventDefault();
      e.stopPropagation(); // 不让主会话的全局 Ctrl+F 再处理
      void openFind();
    } else if (e.key === "F3" && findOpen) {
      e.preventDefault();
      e.stopPropagation();
      step(e.shiftKey ? -1 : 1);
    } else if (e.key === "Escape" && findOpen) {
      e.preventDefault();
      e.stopPropagation();
      closeFind();
    }
  }

  function onFindKeydown(e: KeyboardEvent) {
    if (e.key === "Enter" && !e.isComposing) {
      e.preventDefault();
      step(e.shiftKey ? -1 : 1);
    }
  }

  // 切换文件时保留查找框，但不沿用上一个文件的当前项；Markdown 默认进入预览态
  let lastPath = "";
  $effect(() => {
    const p = ed?.path ?? "";
    if (p !== lastPath) {
      lastPath = p;
      cur = -1;
      mdPreview = !!ed && !ed.binary && MD_EXT_RE.test(p);
      svgPreview = true;
    }
  });
  // 从预览切回编辑态时：同步行号槽/着色层样式与滚动
  $effect(() => {
    if (!mdPreview && taEl && gutterEl) {
      void tick().then(() => {
        syncMirrorStyle();
        if (hlReady && hlEl) paintHl();
      });
    }
  });

  // ================= 代码着色 =================
  // 与查找同样的「镜像」思路：textarea 文字设为透明（光标、选区、输入照常），
  // 其下叠一层逐像素对齐的着色层显示彩色文字。着色层必须与 textarea 内容逐帧一致，
  // 否则会看到错位的字，所以：
  //  - 语法加载后同步着色，与按键在同一帧内完成。着色层按 40 行分块，每次只替换
  //    内容变了的块（通常就一块），DOM 与重排开销和文件大小基本无关；
  //  - 预计着色耗时超过 HL_SYNC_MS 时，编辑期间先隐藏着色层、露出 textarea 自身的文字，
  //    停手 HL_DEBOUNCE 后再着色——大文件打字不卡，只是暂时不带颜色。
  //    预计耗时 = 分词速率（毫秒/字符，滑动平均）× 当前长度 + 增量更新 DOM 的耗时（滑动平均）。
  //    分词与长度成正比、DOM 增量更新基本恒定，分开估计比「上一次总耗时」稳。
  //    计时噪声（冷启动 JIT、GC）只会让样本变慢，所以更快的样本立即采纳、更慢的只缓慢上调；
  //    打开文件时那次分词是冷的（慢 3–5 倍），预计值落在临界区间时空闲再测一次热的；
  //  - 超过 HL_MAX 字符不着色（工具栏提示）；
  //  - 输入法组字期间同样露出 textarea 文字，组字下划线等由浏览器原样绘制。
  const HL_PREF_KEY = "shidrive.editor.highlight";
  const HL_MAX = 300_000;
  const HL_SYNC_MS = 12;
  const HL_DEBOUNCE = 200;
  let hlEl: HTMLDivElement | undefined = $state();
  let hlEnabled = $state(readHlPref());
  let hlReady = $state(false); // 着色层有内容（hlBlocks 非空）
  let hlStale = $state(false);
  let composing = $state(false);
  let langVersion = $state(0); // 语法异步加载完成后 +1，触发重新着色

  function readHlPref(): boolean {
    try {
      return localStorage.getItem(HL_PREF_KEY) !== "0";
    } catch {
      return true;
    }
  }
  function toggleHl() {
    hlEnabled = !hlEnabled;
    try {
      localStorage.setItem(HL_PREF_KEY, hlEnabled ? "1" : "0");
    } catch {}
  }

  const lang = $derived(ed && !ed.binary ? langForPath(ed.path) : null);
  const hlTooBig = $derived(!!lang && (ed?.content.length ?? 0) > HL_MAX);
  const hlShown = $derived(hlReady && !hlStale && !composing);

  let hlTimer: ReturnType<typeof setTimeout> | null = null;
  let tokRate = 0; // 分词速率 ms/字符（0 = 尚未测得）
  let paintMs = 3; // 增量更新 DOM + 排版 ms
  const settle = (old: number, v: number) => (!old || v < old ? v : old * 0.8 + v * 0.2);
  const predictHlMs = (len: number) => tokRate * len + paintMs;
  function measureTokenize(src: string, l: string): number {
    const t0 = performance.now();
    const blocks = highlightToBlocks(src, l);
    const ms = performance.now() - t0;
    if (src.length > 4000) tokRate = settle(tokRate, ms / src.length); // 太短的样本计时噪声大
    return blocks.length;
  }
  // 打开文件后空闲时补测一次热的分词速率（只分词、不动 DOM）
  function scheduleWarmMeasure(path: string, l: string) {
    const run = () => {
      const e = app.editor;
      if (!e || e.path !== path || lang !== l || !hlEnabled) return;
      const p = predictHlMs(e.content.length);
      if (p >= HL_SYNC_MS && p < HL_SYNC_MS * 4) measureTokenize(e.content, l);
    };
    const w = window as Window & { requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => number };
    if (w.requestIdleCallback) w.requestIdleCallback(run, { timeout: 1000 });
    else setTimeout(run, 300);
  }
  let hlKey = ""; // 当前着色内容对应的「路径 + 语言」
  let hlBlocks: string[] = []; // 最新着色结果（每块 HTML）
  let hlPainted: string[] = []; // 已写入 hlPaintedEl 的块
  let hlPaintedEl: HTMLDivElement | undefined;
  const requestedSubs = new Set<string>();

  function clearHl() {
    if (hlTimer) clearTimeout(hlTimer);
    hlTimer = null;
    hlBlocks = [];
    hlReady = false;
    hlStale = false;
    hlKey = "";
  }
  /** 把 hlBlocks 增量写入着色层：只替换变化的块，返回替换的块数。着色层节点换了（开关/切换文件）则全量重写 */
  function paintHl(): number {
    const el = hlEl;
    if (!el) return 0;
    if (el !== hlPaintedEl) {
      el.replaceChildren();
      hlPainted = [];
      hlPaintedEl = el;
    }
    const kids = el.children;
    const n = hlBlocks.length;
    let changed = 0;
    for (let i = 0; i < n; i++) {
      if (hlPainted[i] === hlBlocks[i]) continue;
      changed++;
      let blk = kids[i] as HTMLSpanElement | undefined;
      if (!blk) {
        blk = document.createElement("span");
        el.appendChild(blk);
      }
      blk.innerHTML = hlBlocks[i]; // highlight.ts 已对文本做 HTML 转义，只含 <span class="tk-*">
    }
    while (kids.length > n) kids[kids.length - 1].remove();
    hlPainted = hlBlocks;
    return changed;
  }
  // Markdown 代码块等运行时才知道的子语言：加载一次，完成后重新着色
  function onMissingLang(name: string) {
    if (requestedSubs.has(name)) return;
    requestedSubs.add(name);
    void loadLang(name).then((ok) => {
      if (ok) langVersion++;
    });
  }
  function runHighlight() {
    if (hlTimer) clearTimeout(hlTimer);
    hlTimer = null;
    const e = app.editor;
    const l = lang;
    if (!e || e.binary || !l || !hlEnabled || e.content.length > HL_MAX || !langLoaded(l)) {
      clearHl();
      return;
    }
    const isNewKey = `${e.path}\u0000${l}` !== hlKey;
    const t0 = performance.now();
    // textarea 的值把 CRLF 规范成 LF（光标位置也按 LF 算），着色层跟它保持一致
    const src = e.content.includes("\r") ? e.content.replace(/\r\n?/g, "\n") : e.content;
    hlBlocks = highlightToBlocks(src, l, onMissingLang);
    const tokenizeMs = performance.now() - t0;
    if (src.length > 4000) tokRate = settle(tokRate, tokenizeMs / src.length); // 太短的样本计时噪声大
    hlKey = `${e.path}\u0000${l}`;
    hlStale = false;
    if (isNewKey) scheduleWarmMeasure(e.path, l);
    if (hlEl && hlReady) {
      // 常规路径：同步写入并在这里就完成排版，计入耗时（反正绘制前也要排）
      const changed = paintHl();
      void hlEl.scrollHeight;
      // 整层重写（切换文件、打开了块注释）的 DOM 耗时不代表常规按键，不计入 paintMs
      if (changed <= 2) paintMs = settle(paintMs, performance.now() - t0 - tokenizeMs);
      if (isNewKey) syncMirrorStyle();
      else syncScroll();
    } else {
      // 着色层刚出现：等 {#if} 创建节点后再写入、对齐样式
      hlReady = true;
      void tick().then(() => {
        paintHl();
        syncMirrorStyle();
      });
    }
  }

  $effect(() => {
    const content = ed?.content ?? "";
    const path = ed?.path ?? "";
    const l = lang;
    void langVersion;
    if (!hlEnabled || !l || ed?.binary || content.length > HL_MAX) {
      clearHl();
      return;
    }
    if (!langLoaded(l)) {
      clearHl(); // 语法到位前显示纯文本（textarea 自身文字）
      void loadLangDeep(l).then((ok) => {
        if (ok) langVersion++;
      });
      return;
    }
    // 新打开/切换文件：总是立即着色；编辑中：够快就同步，否则防抖
    // runHighlight 读写 hlReady/hlEl，不能让它们成为本 effect 的依赖（依赖已在上面读取）
    if (`${path}\u0000${l}` !== hlKey || predictHlMs(content.length) < HL_SYNC_MS) {
      untrack(runHighlight);
      return;
    }
    hlStale = true;
    if (hlTimer) clearTimeout(hlTimer);
    hlTimer = setTimeout(runHighlight, HL_DEBOUNCE);
  });
  $effect(() => () => {
    if (hlTimer) clearTimeout(hlTimer);
  });

  // 配色明暗跟随编辑区的实际底色，而不是 data-theme：皮肤只给颜色变量、不声明明暗，
  // 深色主题配浅色皮肤（如薄荷汽水）时按 data-theme 选会得到浅底配浅字
  let areaEl: HTMLDivElement | undefined = $state();
  let hlScheme = $state<"dark" | "light">("dark");
  function detectScheme() {
    if (!areaEl) return;
    let light = document.documentElement.dataset.theme === "light";
    const m = getComputedStyle(areaEl).backgroundColor.match(/[\d.]+/g);
    if (m && m.length >= 3 && (m.length < 4 || +m[3] >= 0.5)) {
      const [r, g, b] = m.map(Number);
      light = 0.2126 * r + 0.7152 * g + 0.0722 * b > 140;
    }
    hlScheme = light ? "light" : "dark";
  }
  $effect(() => {
    if (!areaEl || !hlReady) return;
    detectScheme();
    // 切换主题/皮肤：html/body 属性或 <head> 里的皮肤样式变化时重新判断（按帧合并）
    let raf = 0;
    const mo = new MutationObserver(() => {
      if (!raf) raf = requestAnimationFrame(() => ((raf = 0), detectScheme()));
    });
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme", "style", "class"] });
    mo.observe(document.body, { attributes: true, attributeFilter: ["data-skin", "style", "class"] });
    mo.observe(document.head, { childList: true, subtree: true, characterData: true });
    return () => {
      mo.disconnect();
      if (raf) cancelAnimationFrame(raf);
    };
  });

  const hlTitle = $derived(
    hlTooBig
      ? t("文件较大（超过 300 KB），已关闭代码着色")
      : hlEnabled
        ? t("代码着色：开（点击关闭）")
        : t("代码着色：关（点击开启）"),
  );
</script>

<!-- 根节点可聚焦 + 键盘监听：让 Ctrl+F/F3/Esc 在焦点位于编辑器任意位置时都归文件查找 -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div class="editor" data-find-scope="editor" tabindex="-1" role="region" aria-label={t("文件查看器")} onkeydown={onRootKeydown}>
  <div class="pbar">
    <Icon name="file" size={13} />
    <span class="ppath" title={ed.path}>{relPath(ed.path)}</span>
    {#if ed.dirty}<span class="badge warn">{t("未保存")}</span>{/if}
    <span class="spacer"></span>
    {#if isSvg}
      <button
        class="btn ghost sm"
        class:active={svgPreview}
        title={svgPreview ? t("切换回源码编辑") : t("预览图片")}
        aria-pressed={svgPreview}
        onclick={() => (svgPreview = !svgPreview)}
      >{svgPreview ? t("源码") : t("预览")}</button>
    {/if}
    {#if showImage}
      {#if imgDim}<span class="img-meta">{imgDim.w} × {imgDim.h}{imgSize ? ` · ${fmtBytes(imgSize)}` : ""}</span>{/if}
      <button class="btn ghost sm" title={t("缩小")} onclick={() => stepImgZoom(-1)}>－</button>
      <button class="btn ghost sm" title={t("适应窗口 / 100%")} onclick={() => (imgZoom = imgZoom === "fit" ? 1 : "fit")}>{imgZoom === "fit" ? t("适应") : `${Math.round(imgZoom * 100)}%`}</button>
      <button class="btn ghost sm" title={t("放大")} onclick={() => stepImgZoom(1)}>＋</button>
      <button class="btn ghost sm" title={t("用系统默认程序打开")} onclick={() => api.fsOpenDefault(ed.path).catch((e) => toast("error", String(e)))}>↗</button>
    {/if}
    {#if isMarkdown}
      <button
        class="btn ghost sm"
        class:active={mdPreview}
        title={mdPreview ? t("切换回源码编辑") : t("预览 Markdown")}
        aria-pressed={mdPreview}
        onclick={() => (mdPreview = !mdPreview)}
      >{mdPreview ? t("编辑") : t("预览")}</button>
    {/if}
    {#if !ed.binary}
      <button
        class="btn ghost sm eol"
        title={t("当前换行符：{eol}（点击切换并保存）", { eol: ed.eol === "\r\n" ? "CRLF (Windows)" : "LF (Unix)" })}
        onclick={toggleEol}
      >{ed.eol === "\r\n" ? "CRLF" : "LF"}</button>
    {/if}
    {#if !ed.binary && lang && !mdPreview}
      <!-- 语言名 + 着色开关（偏好存 localStorage，默认开） -->
      <button
        class="btn ghost sm lang"
        class:off={!hlEnabled || hlTooBig}
        title={hlTitle}
        aria-pressed={hlEnabled}
        onclick={toggleHl}
      >{LANG_LABEL[lang] ?? lang}</button>
    {/if}
    {#if !ed.binary}
      <button class="btn ghost sm" title={t("查找 (Ctrl+F)")} onclick={() => void openFind()}>⌕</button>
    {/if}
    <button class="btn ghost sm" title={t("在资源管理器中显示")} onclick={() => api.fsOpenExplorer(ed.path).catch((e) => toast("error", String(e)))}><Icon name="folder" size={13} /></button>
    <button class="btn ghost sm" title={t("收起（文件树中可再次打开）")} onclick={collapse}><Icon name="close" size={13} /></button>
  </div>
  {#if findOpen && !ed.binary}
    <div class="findbar" role="search">
      <input
        bind:this={findInput}
        bind:value={query}
        onkeydown={onFindKeydown}
        placeholder={t("在文件中查找…")}
        spellcheck="false"
      />
      <span class="fcount" class:none={!!query && !hits.list.length}>
        {#if !query}
          &nbsp;
        {:else if !hits.list.length}
          {t("无结果")}
        {:else}
          {curShown + 1}/{hits.list.length}{hits.more ? "+" : ""}
        {/if}
      </span>
      <button class="btn ghost sm" class:on={caseSensitive} title={t("区分大小写")} aria-pressed={caseSensitive} onclick={() => (caseSensitive = !caseSensitive)}>Aa</button>
      <button class="btn ghost sm" title={t("上一个 (Shift+Enter)")} disabled={!hits.list.length} onclick={() => step(-1)}>↑</button>
      <button class="btn ghost sm" title={t("下一个 (Enter)")} disabled={!hits.list.length} onclick={() => step(1)}>↓</button>
      <button class="btn ghost sm" title={t("关闭 (Esc)")} onclick={() => closeFind()}><Icon name="close" size={12} /></button>
    </div>
  {/if}
  {#if showImage}
    <div class="img-preview">
      {#if imgLoading}
        <div class="empty">{t("加载图片中…")}</div>
      {:else if imgErr}
        <div class="empty">{imgErr}</div>
      {:else if imgUrl}
        <div class="img-stage" class:fit={imgZoom === "fit"}>
          <img
            src={imgUrl}
            alt={relPath(ed.path)}
            style={imgZoom === "fit" ? "" : `width:${imgDim ? Math.round(imgDim.w * imgZoom) + "px" : `${Math.round(imgZoom * 100)}%`}; max-width:none; max-height:none;`}
            onload={(e) => {
              const el = e.currentTarget as HTMLImageElement;
              if (el.naturalWidth && el.naturalHeight) imgDim = { w: el.naturalWidth, h: el.naturalHeight };
            }}
            onerror={() => {
              // 扩展名是图片但内容损坏 / 其实不是图片：给出明确提示，而不是留一块空白
              imgUrl = "";
              imgErr = t("无法预览这个图片（文件可能已损坏或不是有效的图片）");
            }}
          />
        </div>
      {/if}
    </div>
  {:else if ed.binary}
    <div class="empty">{t("无法预览二进制文件")}</div>
  {:else if isMarkdown && mdPreview}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="md-preview md" onclick={onPreviewClick}>{@html previewHtml}</div>
  {:else}
    <div class="editor-body">
      <div class="gutter" bind:this={gutterEl} style="min-width: calc({gutterCh}ch + 20px)" aria-hidden="true">{lineNums}</div>
      <div class="area" bind:this={areaEl}>
        {#if mirrorHtml}
          <!-- 高亮镜像：内容已逐段 HTML 转义，只插入 <mark> -->
          <div class="mirror" class:stale bind:this={mirrorEl} aria-hidden="true">{@html mirrorHtml}</div>
        {/if}
        {#if hlReady}
          <!-- 着色层：内容由 paintHl() 按块增量写入 -->
          <div class="hl scheme-{hlScheme}" class:hidden={!hlShown} bind:this={hlEl} aria-hidden="true"></div>
        {/if}
        <textarea
          class="editor-area"
          class:hl-on={hlShown}
          bind:this={taEl}
          bind:value={ed.content}
          oninput={queueSave}
          onscroll={syncScroll}
          oncompositionstart={() => (composing = true)}
          oncompositionend={() => (composing = false)}
          spellcheck="false"
        ></textarea>
      </div>
    </div>
  {/if}
</div>

<style>
  .editor {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    background: var(--bg);
    outline: none;
  }
  .pbar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 12px;
    border-bottom: 1px solid var(--border-soft);
    color: var(--text-dim);
  }
  .ppath {
    font-size: 0.85em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .img-meta {
    font-size: 0.78em;
    color: var(--text-faint);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .img-preview {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    background:
      linear-gradient(45deg, color-mix(in srgb, var(--border-soft) 45%, transparent) 25%, transparent 25%, transparent 75%, color-mix(in srgb, var(--border-soft) 45%, transparent) 75%),
      linear-gradient(45deg, color-mix(in srgb, var(--border-soft) 45%, transparent) 25%, transparent 25%, transparent 75%, color-mix(in srgb, var(--border-soft) 45%, transparent) 75%);
    background-size: 16px 16px;
    background-position: 0 0, 8px 8px;
  }
  .img-stage {
    margin: auto;
    padding: 16px;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .img-stage.fit {
    width: 100%;
    height: 100%;
    box-sizing: border-box;
  }
  .img-stage.fit img {
    max-width: 100%;
    max-height: 100%;
    object-fit: contain;
  }
  .img-stage img {
    display: block;
    border-radius: 4px;
    box-shadow: 0 4px 20px #0004;
  }
  .spacer {
    flex: 1;
  }
  .findbar {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 5px 10px;
    border-bottom: 1px solid var(--border-soft);
    background: var(--bg-panel);
  }
  .findbar input {
    flex: 1;
    min-width: 80px;
    max-width: 320px;
    padding: 3px 8px;
    font-size: 0.85em;
  }
  .fcount {
    min-width: 64px;
    padding: 0 6px;
    color: var(--text-faint);
    font-size: 0.8em;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .fcount.none {
    color: var(--danger, #e5534b);
  }
  .findbar .on {
    background: color-mix(in srgb, var(--accent) 22%, transparent);
    color: var(--accent);
  }
  .editor-body {
    flex: 1;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }
  .gutter {
    flex: none;
    overflow: hidden;
    padding: 12px 10px 28px 10px;
    background: var(--bg-panel);
    border-right: 1px solid var(--border-soft);
    color: var(--text-faint);
    font-family: var(--mono);
    font-size: 0.86em;
    line-height: 1.6;
    text-align: right;
    white-space: pre;
    font-variant-numeric: tabular-nums;
    user-select: none;
    pointer-events: none;
  }
  .area {
    position: relative;
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    background: var(--bg);
  }
  .editor-area {
    position: relative;
    z-index: 1;
    flex: 1;
    border: none;
    border-radius: 0;
    background: transparent;
    font-family: var(--mono);
    font-size: 0.86em;
    line-height: 1.6;
    font-variant-ligatures: none;
    font-kerning: none;
    padding: 12px 16px;
    resize: none;
    user-select: text;
    white-space: pre;
    overflow-wrap: normal;
    overflow: auto;
    /* 镜像也预留同宽滚动条槽：有无滚动条时两边的宽度都一致 */
    scrollbar-gutter: stable;
  }
  .eol {
    font-size: 0.76em;
    font-family: var(--mono);
    color: var(--text-faint);
  }
  .md-preview {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 16px 22px 28px;
    user-select: text;
    line-height: 1.7;
    font-size: 0.94em;
    color: var(--text);
  }
  .md-preview :global(h1),
  .md-preview :global(h2),
  .md-preview :global(h3),
  .md-preview :global(h4) {
    margin: 1.1em 0 0.5em;
    line-height: 1.35;
    font-weight: 600;
  }
  .md-preview :global(h1) { font-size: 1.5em; padding-bottom: 0.25em; border-bottom: 1px solid var(--border-soft); }
  .md-preview :global(h2) { font-size: 1.25em; padding-bottom: 0.2em; border-bottom: 1px solid var(--border-soft); }
  .md-preview :global(h3) { font-size: 1.1em; }
  .md-preview :global(p),
  .md-preview :global(ul),
  .md-preview :global(ol),
  .md-preview :global(blockquote),
  .md-preview :global(pre),
  .md-preview :global(table) {
    margin: 0.6em 0;
  }
  .md-preview :global(ul),
  .md-preview :global(ol) {
    padding-left: 1.6em;
  }
  .md-preview :global(blockquote) {
    padding: 4px 12px;
    border-left: 3px solid var(--accent);
    color: var(--text-dim);
    background: color-mix(in srgb, var(--bg-panel) 60%, transparent);
    border-radius: 0 4px 4px 0;
  }
  .md-preview :global(code) {
    font-family: var(--mono);
    font-size: 0.9em;
    background: var(--code-bg);
    padding: 1px 5px;
    border-radius: 4px;
  }
  .md-preview :global(pre) {
    background: var(--code-bg);
    border: 1px solid var(--border-soft);
    border-radius: 6px;
    padding: 10px 12px;
    overflow: auto;
  }
  .md-preview :global(pre code) {
    background: none;
    padding: 0;
  }
  .md-preview :global(table) {
    border-collapse: collapse;
    width: 100%;
    font-size: 0.92em;
  }
  .md-preview :global(th),
  .md-preview :global(td) {
    border: 1px solid var(--border);
    padding: 5px 10px;
    text-align: left;
  }
  .md-preview :global(th) {
    background: var(--bg-panel);
  }
  .md-preview :global(a),
  .md-preview :global(.md-file) {
    color: var(--accent);
    cursor: pointer;
    text-decoration: underline;
  }
  .md-preview :global(img) {
    max-width: 100%;
    border-radius: 6px;
  }
  .md-preview :global(hr) {
    border: none;
    border-top: 1px solid var(--border);
    margin: 1em 0;
  }
  /* 查找镜像与着色层都在 textarea 下面，textarea 必须透明。皮肤的全局规则
     body[data-skin] :is(textarea) { background-color: var(--bg-elev) } 优先级更高，
     会把下面两层整个盖住——这里用更高的优先级保持透明，把皮肤给 textarea 的底色挪到容器上，外观不变 */
  .area > textarea.editor-area {
    background-color: transparent;
  }
  :global(body[data-skin]:not([data-skin=""])) .area {
    background-color: var(--bg-elev);
  }
  .mirror {
    position: absolute;
    inset: 0;
    overflow: hidden;
    scrollbar-gutter: stable;
    white-space: pre;
    overflow-wrap: normal;
    font-variant-ligatures: none;
    font-kerning: none;
    color: transparent;
    pointer-events: none;
    user-select: none;
  }
  .mirror.stale {
    visibility: hidden;
  }
  .lang {
    font-size: 0.78em;
    color: var(--text-dim);
  }
  .lang.off {
    color: var(--text-faint);
    text-decoration: line-through;
    text-decoration-color: color-mix(in srgb, var(--text-faint) 60%, transparent);
  }
  /* 着色层：位于查找镜像之上、textarea 之下；背景透明，查找的 <mark> 底色能透上来 */
  .hl {
    position: absolute;
    inset: 0;
    overflow: hidden;
    scrollbar-gutter: stable;
    white-space: pre;
    overflow-wrap: normal;
    font-variant-ligatures: none;
    font-kerning: none;
    color: var(--text);
    pointer-events: none;
    user-select: none;
  }
  .hl.hidden {
    visibility: hidden;
  }
  .editor-area.hl-on {
    color: transparent;
    caret-color: var(--text);
  }
  .editor-area.hl-on::selection {
    color: transparent;
    background: color-mix(in srgb, var(--accent) 32%, transparent);
  }
  /* 默认配色：深底 One Dark 风格、浅底 GitHub 风格。皮肤可定义 --hl-kwd 等变量覆盖 */
  .hl.scheme-dark {
    --hlx-kwd: #c678dd;
    --hlx-str: #98c379;
    --hlx-cmnt: #7f848e;
    --hlx-num: #d19a66;
    --hlx-func: #61afef;
    --hlx-type: #e5c07b;
    --hlx-class: #e5c07b;
    --hlx-var: #e06c75;
    --hlx-oper: #56b6c2;
    --hlx-bool: #d19a66;
    --hlx-esc: #56b6c2;
    --hlx-section: #e06c75;
    --hlx-insert: #98c379;
    --hlx-deleted: #e06c75;
    --hlx-err: #f44747;
  }
  .hl.scheme-light {
    --hlx-kwd: #cf222e;
    --hlx-str: #0a3069;
    --hlx-cmnt: #6e7781;
    --hlx-num: #0550ae;
    --hlx-func: #8250df;
    --hlx-type: #953800;
    --hlx-class: #953800;
    --hlx-var: #116329;
    --hlx-oper: #0550ae;
    --hlx-bool: #0550ae;
    --hlx-esc: #0a3069;
    --hlx-section: #0550ae;
    --hlx-insert: #116329;
    --hlx-deleted: #82071e;
    --hlx-err: #cf222e;
  }
  .hl :global(.tk-kwd) { color: var(--hl-kwd, var(--hlx-kwd)); }
  .hl :global(.tk-str) { color: var(--hl-str, var(--hlx-str)); }
  .hl :global(.tk-cmnt) { color: var(--hl-cmnt, var(--hlx-cmnt)); }
  .hl :global(.tk-num) { color: var(--hl-num, var(--hlx-num)); }
  .hl :global(.tk-func) { color: var(--hl-func, var(--hlx-func)); }
  .hl :global(.tk-type) { color: var(--hl-type, var(--hlx-type)); }
  .hl :global(.tk-class) { color: var(--hl-class, var(--hlx-class)); }
  .hl :global(.tk-var) { color: var(--hl-var, var(--hlx-var)); }
  .hl :global(.tk-oper) { color: var(--hl-oper, var(--hlx-oper)); }
  .hl :global(.tk-bool) { color: var(--hl-bool, var(--hlx-bool)); }
  .hl :global(.tk-esc) { color: var(--hl-esc, var(--hlx-esc)); }
  .hl :global(.tk-section) { color: var(--hl-section, var(--hlx-section)); }
  .hl :global(.tk-insert) { color: var(--hl-insert, var(--hlx-insert)); }
  .hl :global(.tk-deleted) { color: var(--hl-deleted, var(--hlx-deleted)); }
  .hl :global(.tk-err) { color: var(--hl-err, var(--hlx-err)); }
  .mirror :global(mark) {
    color: transparent;
    background: color-mix(in srgb, var(--warn, #d4a72c) 38%, transparent);
    border-radius: 2px;
  }
  .mirror :global(mark.cur) {
    background: color-mix(in srgb, var(--accent) 60%, transparent);
    box-shadow: 0 0 0 1px var(--accent);
  }
</style>
