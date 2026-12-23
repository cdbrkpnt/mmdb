// mmdb console core: client, session, theme, routing and UI primitives.
// Plain ES module, no framework. Views import from here.

import { Mmdb, MmdbError } from "../vendor/mmdb-client.js";

// ------------------------------------------------------------ persisted state

const PREFS_KEY = "mmdb-ui-prefs";
const SESSION_KEY = "mmdb-ui-session";

function readJson(key, fallback) {
  try { return { ...fallback, ...JSON.parse(localStorage.getItem(key) || "{}") }; } catch { return { ...fallback }; }
}
function writeJson(key, value) {
  try { localStorage.setItem(key, JSON.stringify(value)); } catch { /* storage unavailable */ }
}

export const prefs = readJson(PREFS_KEY, { url: location.origin, mode: "system", accent: "teal", density: "comfortable", fontSize: "m", db: "default", showSystem: false, collapsed: false });
export function savePrefs(patch) { Object.assign(prefs, patch); writeJson(PREFS_KEY, prefs); }

let session = readJson(SESSION_KEY, { token: "", user: null });
export function getSession() { return session; }
export function setSession(next) { session = { token: "", user: null, ...next }; writeJson(SESSION_KEY, session); db.setToken(session.token || undefined); }

export const db = new Mmdb({ url: prefs.url, token: session.token || undefined, db: prefs.db });

// Server capabilities discovered at boot
export const server = { version: "", authAvailable: true, authRequired: false, setupRequired: false, databasesAvailable: true, reachable: false };

// ------------------------------------------------------------ requests

export const requestLog = [];
const listeners = { unauthorized: [] };
export function onUnauthorized(fn) { listeners.unauthorized.push(fn); }

export async function call(req) {
  const t0 = performance.now();
  try {
    const out = await db.execute(req);
    requestLog.unshift({ at: new Date(), req, ms: performance.now() - t0, ok: true });
    requestLog.splice(300);
    return out;
  } catch (e) {
    requestLog.unshift({ at: new Date(), req, ms: performance.now() - t0, ok: false, error: describeError(e) });
    requestLog.splice(300);
    if (e instanceof MmdbError && e.status === 401 && server.authAvailable) listeners.unauthorized.forEach((fn) => fn(e));
    throw e;
  }
}
export function describeError(e) {
  if (e instanceof MmdbError) return `${e.status} ${e.code}: ${e.message}`;
  if (e instanceof TypeError) return `network: ${e.message} (is the server reachable at ${prefs.url}?)`;
  return e && e.message ? e.message : String(e);
}
export const isStatus = (e, status) => e instanceof MmdbError && e.status === status;
export { MmdbError };

// ------------------------------------------------------------ DOM helpers

export function el(tag, attrs = {}, ...children) {
  const n = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") n.className = v;
    else if (k.startsWith("on") && typeof v === "function") n.addEventListener(k.slice(2), v);
    else if (k === "value") n.value = v;
    else if (k === "checked") n.checked = !!v;
    else if (k === "dataset") Object.assign(n.dataset, v);
    else n.setAttribute(k, v === true ? "" : v);
  }
  append(n, children);
  return n;
}
function append(n, children) {
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false) continue;
    n.appendChild(typeof c === "string" || typeof c === "number" ? document.createTextNode(String(c)) : c);
  }
}
export const fmtJson = (v) => JSON.stringify(v, null, 2);
export const short = (v, n = 140) => { const s = typeof v === "string" ? v : JSON.stringify(v); return s === undefined ? "" : s.length > n ? s.slice(0, n - 3) + "..." : s; };
export function parseJson(text, what = "JSON") {
  if (!text || !text.trim()) return undefined;
  try { return JSON.parse(text); } catch (e) { throw new Error(`${what} is not valid JSON: ${e.message}`); }
}
export function setStatus(container, node) { container.textContent = ""; if (node) container.appendChild(node); }
export function formatBytes(n) { if (n < 1024) return `${n} B`; if (n < 1048576) return `${(n / 1024).toFixed(1)} KB`; if (n < 1073741824) return `${(n / 1048576).toFixed(1)} MB`; return `${(n / 1073741824).toFixed(2)} GB`; }
export function formatNumber(n) { return typeof n === "number" ? n.toLocaleString("en-US") : String(n ?? "?"); }
export function timeAgo(iso) {
  const t = typeof iso === "string" ? Date.parse(iso) : iso instanceof Date ? iso.getTime() : Number(iso);
  if (!t) return "";
  const s = Math.round((Date.now() - t) / 1000);
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.round(s / 60)}m ago`;
  if (s < 86400) return `${Math.round(s / 3600)}h ago`;
  return `${Math.round(s / 86400)}d ago`;
}

// ------------------------------------------------------------ components

export function btn(label, onclick, opts = {}) {
  return el("button", { class: `btn ${opts.kind || ""} ${opts.size || ""}`.trim(), type: "button", onclick, title: opts.title, disabled: opts.disabled, "aria-pressed": opts.pressed }, opts.icon ? icon(opts.icon) : null, label);
}
export function chip(text, kind = "neutral") { return el("span", { class: `chip ${kind}` }, text); }
export function errorBox(e) { return el("div", { class: "notice bad", role: "alert" }, icon("alert"), el("span", {}, typeof e === "string" ? e : describeError(e))); }
export function notice(text, kind = "info") { return el("div", { class: `notice ${kind}` }, el("span", {}, text)); }
export function loading(text = "Loading") { return el("div", { class: "loading" }, el("span", { class: "spinner", "aria-hidden": "true" }), `${text}...`); }
export function skeleton(rows = 4) { return el("div", { class: "skeleton", "aria-busy": "true" }, Array.from({ length: rows }, () => el("div", { class: "sk-row" }))); }
export function empty(text, action) { return el("div", { class: "empty" }, icon("empty"), el("p", {}, text), action || null); }
export function pre(v) { return el("pre", { class: "code" }, typeof v === "string" ? v : fmtJson(v)); }
export function kpi(value, label, hint) { return el("div", { class: "kpi" }, el("div", { class: "kpi-v" }, typeof value === "number" ? formatNumber(value) : String(value)), el("div", { class: "kpi-k" }, label), hint ? el("div", { class: "kpi-h" }, hint) : null); }
/** Page header: title, lede and optional action buttons. */
export function head(title, lede, actions) { return el("div", { class: "page-head" }, el("div", {}, el("h1", {}, title), lede ? el("p", { class: "lede" }, lede) : null), actions ? el("div", { class: "row" }, actions) : null); }
/** A coloured status dot with a label: kind ok|warn|bad|neutral. */
export function statusDot(kind, label) { return el("span", { class: `status ${kind}` }, el("span", { class: "status-dot", "aria-hidden": "true" }), label); }
export function card(title, body, actions) {
  return el("section", { class: "card" }, title ? el("header", { class: "card-head" }, typeof title === "string" ? el("h2", {}, title) : title, actions ? el("div", { class: "row" }, actions) : null) : null, el("div", { class: "card-body" }, body));
}
export function field(label, control, hint) { return el("label", { class: "field" }, el("span", { class: "field-label" }, label), control, hint ? el("span", { class: "field-hint" }, hint) : null); }
export function toggle(label, control) { return el("label", { class: "field inline" }, control, el("span", {}, label)); }
export function tabs(items, initial) {
  const bar = el("div", { class: "tabs", role: "tablist" });
  const body = el("div", { class: "tab-body" });
  const activate = (key) => {
    bar.querySelectorAll("button").forEach((b) => b.setAttribute("aria-selected", String(b.dataset.key === key)));
    body.textContent = "";
    const it = items.find((i) => i.key === key); if (it) body.appendChild(it.render());
  };
  for (const it of items) bar.appendChild(el("button", { type: "button", role: "tab", dataset: { key: it.key }, "aria-selected": "false", onclick: () => activate(it.key) }, it.label));
  activate(initial || items[0].key);
  return el("div", { class: "tabset" }, bar, body);
}

export async function copyText(text) {
  try { await navigator.clipboard.writeText(text); toast("Copied to clipboard"); }
  catch { toast("Clipboard unavailable: select the text and copy", "bad"); }
}

export function toast(msg, kind = "ok") {
  const t = el("div", { class: `toast ${kind}`, role: "status" }, msg);
  document.getElementById("toasts").appendChild(t);
  requestAnimationFrame(() => t.classList.add("in"));
  setTimeout(() => { t.classList.remove("in"); setTimeout(() => t.remove(), 300); }, kind === "bad" ? 7000 : 3200);
}

// Icons: small inline SVG set (stroke icons, currentColor)
const ICONS = {
  spark: "M12 3v4m0 10v4M3 12h4m10 0h4M5.6 5.6l2.8 2.8m7.2 7.2 2.8 2.8M5.6 18.4l2.8-2.8m7.2-7.2 2.8-2.8",
  brain: "M9 4a3 3 0 0 0-3 3v1a3 3 0 0 0-2 5 3 3 0 0 0 2 5v1a3 3 0 0 0 6 0V4a3 3 0 0 0-3 0zm6 0a3 3 0 0 1 3 3v1a3 3 0 0 1 2 5 3 3 0 0 1-2 5v1a3 3 0 0 1-6 0V4a3 3 0 0 1 3 0z",
  plug: "M9 2v5m6-5v5M6 7h12v3a6 6 0 0 1-12 0V7zm6 9v6",
  db: "M4 6c0-1.7 3.6-3 8-3s8 1.3 8 3-3.6 3-8 3-8-1.3-8-3zm0 0v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3",
  search: "M11 4a7 7 0 1 1 0 14 7 7 0 0 1 0-14zm9 16-4.3-4.3",
  user: "M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zm-8 9c0-3.3 3.6-6 8-6s8 2.7 8 6",
  sun: "M12 7a5 5 0 1 0 0 10 5 5 0 0 0 0-10zm0-5v2m0 16v2M2 12h2m16 0h2M4.9 4.9l1.4 1.4m11.4 11.4 1.4 1.4M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4",
  moon: "M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z",
  menu: "M4 6h16M4 12h16M4 18h16",
  close: "M6 6l12 12M18 6 6 18",
  alert: "M12 3 2 20h20L12 3zm0 7v4m0 3v1",
  empty: "M4 7h16v12H4zM4 7l2-4h12l2 4M9 12h6",
  plus: "M12 5v14M5 12h14",
  chevron: "m9 6 6 6-6 6",
  check: "m5 12 4 4L19 7",
  refresh: "M20 12a8 8 0 1 1-2.3-5.7M20 4v5h-5",
  logout: "M9 4H5v16h4m5-4 4-4-4-4m4 4H9",
  key: "M14 4a6 6 0 1 0 0 12 6 6 0 0 0 0-12zm-4 9-7 7m2-2 2 2m1-5 2 2",
  help: "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zm0 14v-1m-3-6a3 3 0 1 1 3 3v1",
  home: "m3 11 9-8 9 8v10h-6v-6H9v6H3z",
  table: "M3 5h18v14H3zM3 10h18M9 5v14",
  bolt: "M13 2 4 14h7l-1 8 9-12h-7z",
  stream: "M3 8h12M3 12h18M3 16h8",
  box: "M3 7l9-4 9 4v10l-9 4-9-4zm9 4 9-4m-9 4L3 7m9 4v10",
  sync: "M4 12a8 8 0 0 1 14-5.3M20 12a8 8 0 0 1-14 5.3M18 4v4h-4M6 20v-4h4",
  cpu: "M6 6h12v12H6zM9 9h6v6H9zM3 10h3m12 0h3M3 14h3m12 0h3M10 3v3m4-3v3m-4 15v3m4-3v3",
  cluster: "M12 4a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM5 16a2 2 0 1 0 0 4 2 2 0 0 0 0-4zm14 0a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM12 8v3m0 0-6 5m6-5 6 5",
  users: "M9 11a3 3 0 1 0 0-6 3 3 0 0 0 0 6zm8 0a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM3 20c0-3 2.7-5 6-5s6 2 6 5m0-1c.5-2.3 2.3-4 5-4 1.5 0 2.8.5 3.7 1.3",
  gear: "M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6zm8 3-.1 1.6 1.9 1.5-1.8 3.2-2.3-.8a7 7 0 0 1-2.8 1.6l-.4 2.4h-3.7l-.4-2.4a7 7 0 0 1-2.8-1.6l-2.3.8-1.8-3.2 1.9-1.5L4 12l.1-1.6-1.9-1.5 1.8-3.2 2.3.8A7 7 0 0 1 9.1 5l.4-2.4h3.7l.4 2.4a7 7 0 0 1 2.8 1.6l2.3-.8 1.8 3.2-1.9 1.5z",
  clock: "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zm0 4v5l3 2",
  palette: "M12 3a9 9 0 0 0 0 18c1.5 0 2-1 2-2 0-.6-.3-1-.3-1.5 0-1 .8-1.5 1.8-1.5H17a4 4 0 0 0 4-4c0-5-4-9-9-9zM7.5 12a1 1 0 1 0 0-2 1 1 0 0 0 0 2zm3-4a1 1 0 1 0 0-2 1 1 0 0 0 0 2zm5 0a1 1 0 1 0 0-2 1 1 0 0 0 0 2z",
  terminal: "M4 5h16v14H4zM7 9l3 3-3 3m5 0h4",
  trash: "M4 7h16M9 7V4h6v3m-7 0 1 13h6l1-13",
  edit: "m4 20 4-1L19 8l-3-3L5 16zM14 7l3 3",
  copy: "M8 8h12v12H8zM4 16V4h12",
  play: "M7 4v16l13-8z",
  down: "M12 4v12m-5-5 5 5 5-5M4 20h16",
  up: "M12 20V8m-5 5 5-5 5 5M4 4h16",
  link: "M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1m1 7.7a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1",
  history: "M3 12a9 9 0 1 0 3-6.7M3 4v5h5m4-1v5l3 2",
  shards: "M3 5h7v6H3zm11 0h7v6h-7zM3 14h7v6H3zm11 0h7v6h-7z",
  chart: "M4 20V10m5 10V4m5 16v-7m5 7V8",
  shield: "M12 3 4 6v6c0 5 3.5 8 8 9 4.5-1 8-4 8-9V6l-8-3zm-3 9 2 2 4-4",
  dot: "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8z",
};
export function icon(name, cls = "") {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24"); svg.setAttribute("width", "16"); svg.setAttribute("height", "16"); svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor"); svg.setAttribute("stroke-width", "1.8"); svg.setAttribute("stroke-linecap", "round"); svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true"); svg.setAttribute("class", `icon ${cls}`.trim());
  const p = document.createElementNS("http://www.w3.org/2000/svg", "path"); p.setAttribute("d", ICONS[name] || ICONS.help); svg.appendChild(p);
  return svg;
}

// ------------------------------------------------------------ tables

export function table(headers, rows, opts = {}) {
  if (!rows.length && opts.emptyText !== null) return empty(opts.emptyText || "Nothing to show");
  const t = el("table", { class: "table" }, el("thead", {}, el("tr", {}, headers.map((h) => el("th", { class: typeof h === "object" && h.num ? "num" : "" }, typeof h === "object" ? h.label : h)))), el("tbody", {}, rows.map((r) => el("tr", {}, r.map((c, i) => el("td", { class: typeof headers[i] === "object" && headers[i].num ? "num" : "" }, c))))));
  return el("div", { class: "table-wrap" }, t);
}
export function docTable(docs, { actions, maxCols = 10, onRowClick } = {}) {
  if (!docs.length) return empty("No documents");
  const cols = [];
  for (const d of docs) for (const k of Object.keys(d)) if (!cols.includes(k)) cols.push(k);
  cols.sort((a, b) => (a === "_id" ? -1 : b === "_id" ? 1 : a.localeCompare(b)));
  const shown = cols.slice(0, maxCols);
  const t = el("table", { class: "table docs" }, el("thead", {}, el("tr", {}, shown.map((c) => el("th", {}, c)), cols.length > shown.length ? el("th", {}, `+${cols.length - shown.length}`) : null, actions ? el("th", { class: "actions" }, "") : null)));
  const tb = el("tbody");
  for (const d of docs) {
    let open = null;
    const tr = el("tr", { class: "doc-row", tabindex: "0" }, shown.map((c) => el("td", {}, d[c] === undefined ? el("span", { class: "muted" }, "") : cellValue(d[c]))));
    if (cols.length > shown.length) tr.appendChild(el("td", {}, el("span", { class: "muted" }, "...")));
    const expand = () => {
      if (open) { open.remove(); open = null; tr.classList.remove("open"); return; }
      open = el("tr", { class: "doc-detail" }, el("td", { colspan: shown.length + 2 }, jsonView(d)));
      tr.after(open); tr.classList.add("open");
      if (onRowClick) onRowClick(d);
    };
    tr.addEventListener("click", (e) => { if (e.target.closest("button,a")) return; expand(); });
    tr.addEventListener("keydown", (e) => { if (e.key === "Enter") expand(); });
    if (actions) tr.appendChild(el("td", { class: "actions" }, el("div", { class: "row tight" }, actions(d))));
    tb.appendChild(tr);
  }
  t.appendChild(tb);
  return el("div", { class: "table-wrap" }, t);
}
function cellValue(v) {
  if (v === null) return el("span", { class: "tok-null" }, "null");
  if (typeof v === "number") return el("span", { class: "tok-num" }, String(v));
  if (typeof v === "boolean") return el("span", { class: "tok-bool" }, String(v));
  if (typeof v === "string") return el("span", { class: "tok-str" }, short(v, 80));
  if (v && typeof v === "object" && !Array.isArray(v) && Object.keys(v).length === 1 && Object.keys(v)[0].startsWith("$")) return el("span", { class: "tok-tag" }, short(v, 80));
  return el("span", { class: "cell-json" }, short(v, 80));
}

// ------------------------------------------------------------ JSON highlighting and editor

const TOKEN_RE = /("(?:\\.|[^"\\])*")(\s*:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|(true|false)|(null)|([{}\[\],])/g;
export function highlightJson(text) {
  const frag = document.createDocumentFragment();
  let last = 0;
  for (const m of text.matchAll(TOKEN_RE)) {
    if (m.index > last) frag.appendChild(document.createTextNode(text.slice(last, m.index)));
    let cls = "tok-punc";
    if (m[1] !== undefined) cls = m[2] ? "tok-key" : "tok-str";
    else if (m[3] !== undefined) cls = "tok-num";
    else if (m[4] !== undefined) cls = "tok-bool";
    else if (m[5] !== undefined) cls = "tok-null";
    const span = el("span", { class: cls }, m[1] !== undefined ? m[1] : m[0]);
    frag.appendChild(span);
    if (m[2]) frag.appendChild(document.createTextNode(m[2]));
    last = m.index + m[0].length;
  }
  if (last < text.length) frag.appendChild(document.createTextNode(text.slice(last)));
  return frag;
}
export function jsonView(v) { const p = el("pre", { class: "code json" }); p.appendChild(highlightJson(typeof v === "string" ? v : fmtJson(v))); return p; }

/** A syntax-highlighted JSON editor: transparent textarea over a highlighted pre. */
export function jsonEditor({ id, value = "", rows = 8, placeholder = "", onRun } = {}) {
  const ta = el("textarea", { id, class: "json-input", spellcheck: "false", autocapitalize: "off", autocomplete: "off", rows: String(rows), placeholder, "aria-label": id });
  const hl = el("pre", { class: "json-highlight", "aria-hidden": "true" });
  const status = el("div", { class: "editor-status" });
  const wrap = el("div", { class: "json-editor" }, hl, ta, status);
  const render = () => {
    hl.textContent = ""; hl.appendChild(highlightJson(ta.value)); hl.appendChild(document.createTextNode("\n"));
    if (!ta.value.trim()) { status.textContent = ""; wrap.classList.remove("invalid"); return; }
    try { JSON.parse(ta.value); status.textContent = ""; wrap.classList.remove("invalid"); }
    catch (e) { status.textContent = e.message.replace(/^JSON\.parse: /, ""); wrap.classList.add("invalid"); }
  };
  ta.addEventListener("input", render);
  ta.addEventListener("scroll", () => { hl.scrollTop = ta.scrollTop; hl.scrollLeft = ta.scrollLeft; });
  ta.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === "Enter" && onRun) { e.preventDefault(); onRun(); }
    if (e.key === "Tab") { e.preventDefault(); const s = ta.selectionStart; ta.setRangeText("  ", s, ta.selectionEnd, "end"); render(); }
  });
  ta.value = typeof value === "string" ? value : fmtJson(value);
  render();
  const api = {
    el: wrap, textarea: ta,
    get value() { return ta.value; },
    set value(v) { ta.value = typeof v === "string" ? v : fmtJson(v); render(); },
    parse(what) { return parseJson(ta.value, what); },
    format() { try { ta.value = fmtJson(JSON.parse(ta.value)); render(); } catch (e) { toast(describeError(e), "bad"); } },
    focus() { ta.focus(); },
  };
  return api;
}

// ------------------------------------------------------------ dialogs

const modal = () => document.getElementById("modal");
export function openModal(title, body, actions = [], opts = {}) {
  const m = modal();
  m.querySelector("#modal-title").textContent = title;
  const b = m.querySelector("#modal-body"); b.textContent = ""; b.appendChild(body);
  const a = m.querySelector("#modal-actions"); a.textContent = ""; for (const act of actions) a.appendChild(act);
  m.querySelector(".modal").classList.toggle("wide", !!opts.wide);
  m.classList.remove("hidden");
  const first = b.querySelector("input,textarea,select,button"); if (first) first.focus();
}
let onModalClose = null;
export function closeModal() { modal().classList.add("hidden"); const cb = onModalClose; onModalClose = null; if (cb) cb(); }
export function confirmDialog(title, text, okLabel = "Confirm", kind = "danger") {
  return new Promise((resolve) => {
    let done = false;
    const finish = (v) => { if (done) return; done = true; onModalClose = null; closeModal(); resolve(v); };
    openModal(title, el("p", {}, text), [btn("Cancel", () => finish(false)), btn(okLabel, () => finish(true), { kind })]);
    // Esc or a backdrop click counts as cancel.
    onModalClose = () => { if (!done) { done = true; resolve(false); } };
  });
}
export function jsonDialog(title, initial, okLabel, onOk, opts = {}) {
  const ed = jsonEditor({ id: "dlg-json", value: initial, rows: opts.rows || 10 });
  const err = el("div");
  openModal(title, el("div", { class: "stack" }, ed.el, err), [
    btn("Format", () => ed.format()),
    btn("Cancel", closeModal),
    btn(okLabel, async () => { try { await onOk(ed.parse("Document")); closeModal(); } catch (e) { setStatus(err, errorBox(e)); } }, { kind: "primary" }),
  ], { wide: true });
  ed.focus();
}
export function infoDialog(title, body) { openModal(title, body, [btn("Close", closeModal)], { wide: true }); }

// ------------------------------------------------------------ theme

export const ACCENTS = ["teal", "indigo", "amber", "rose", "emerald", "slate"];
const mq = matchMedia("(prefers-color-scheme: dark)");
export function applyTheme() {
  const root = document.documentElement;
  const mode = prefs.mode === "system" ? (mq.matches ? "dark" : "light") : prefs.mode;
  root.dataset.theme = mode;
  root.dataset.accent = ACCENTS.includes(prefs.accent) ? prefs.accent : "teal";
  root.dataset.density = prefs.density === "compact" ? "compact" : "comfortable";
  root.dataset.fontsize = ["s", "m", "l"].includes(prefs.fontSize) ? prefs.fontSize : "m";
  root.style.colorScheme = mode;
}
mq.addEventListener("change", applyTheme);
export function cycleMode() { const order = ["system", "light", "dark"]; savePrefs({ mode: order[(order.indexOf(prefs.mode) + 1) % 3] }); applyTheme(); toast(`Theme: ${prefs.mode}`); }

// ------------------------------------------------------------ databases

export const dbState = { list: [], current: prefs.db || "default" };
export async function refreshDatabases() {
  try {
    const r = await call({ listDatabases: true, includeSystem: !!prefs.showSystem, db: null });
    dbState.list = (r.databases || []).map((d) => (typeof d === "string" ? { name: d } : d));
    server.databasesAvailable = true;
  } catch (e) {
    if (isStatus(e, 400) || isStatus(e, 501)) { server.databasesAvailable = false; dbState.list = [{ name: "default" }]; }
    else throw e;
  }
  if (!dbState.list.some((d) => d.name === dbState.current)) {
    if (!dbState.list.length) dbState.list = [{ name: "default" }];
    if (!dbState.list.some((d) => d.name === "default") && dbState.current === "default") dbState.list.unshift({ name: "default" });
    if (!dbState.list.some((d) => d.name === dbState.current)) dbState.current = dbState.list[0].name;
  }
  selectDatabase(dbState.current, false);
  return dbState.list;
}
export function selectDatabase(name, announce = true) {
  dbState.current = name;
  savePrefs({ db: name });
  db.setDb(server.databasesAvailable ? name : undefined);
  document.querySelectorAll("[data-db-name]").forEach((n) => { n.textContent = name; });
  if (announce) dispatchEvent(new CustomEvent("mmdb:db", { detail: name }));
}

/** Collections of the current database with short names. */
export async function listCollections() {
  const r = await call({ listCollections: true });
  const cols = (r.collections || []).map((c) => ({ ...c, short: c.collection || shortName(c.name) }));
  return cols.filter((c) => !c.short.startsWith("_ui_") && (prefs.showSystem || !String(c.name).startsWith("_system.")));
}
export function shortName(full) { const s = String(full); const i = s.indexOf("."); return i > 0 ? s.slice(i + 1) : s; }
export function collectionSelect(id, stored, onchange, filter) {
  const sel = el("select", { id, "aria-label": "Collection" });
  sel.appendChild(el("option", { value: "" }, "Loading collections..."));
  const load = () => listCollections().then((cols) => {
    if (filter) cols = cols.filter(filter);
    sel.textContent = "";
    if (!cols.length) sel.appendChild(el("option", { value: "" }, "No collections yet"));
    for (const c of cols) sel.appendChild(el("option", { value: c.short }, c.short));
    const want = localStorage.getItem(stored);
    if (want && cols.some((c) => c.short === want)) sel.value = want;
    if (onchange) onchange(sel.value);
  }).catch((e) => { sel.textContent = ""; sel.appendChild(el("option", { value: "" }, describeError(e))); });
  load();
  sel.addEventListener("change", () => { localStorage.setItem(stored, sel.value); if (onchange) onchange(sel.value); });
  sel.reload = load;
  return sel;
}

// ------------------------------------------------------------ auth helpers

export function isAdmin() { const u = getSession().user; return !server.authRequired || !server.authAvailable || (u && u.roles && u.roles.includes("admin")); }
export function currentUser() { return getSession().user; }

// ------------------------------------------------------------ router

export const views = {};
export const NAV = [
  { group: "Overview", items: [{ key: "home", label: "Dashboard", icon: "home" }] },
  { group: "Data", items: [{ key: "collections", label: "Collections", icon: "db" }, { key: "documents", label: "Documents", icon: "table" }, { key: "query", label: "Query", icon: "terminal" }, { key: "indexes", label: "Indexes", icon: "bolt" }, { key: "history", label: "History", icon: "history" }] },
  { group: "Streams", items: [{ key: "changes", label: "Changes", icon: "stream" }, { key: "live", label: "Live pipelines", icon: "play" }] },
  { group: "Storage", items: [{ key: "kv", label: "Key-value", icon: "key" }, { key: "blobs", label: "Blobs", icon: "box" }] },
  { group: "Sync", items: [{ key: "sync", label: "Offline replica", icon: "sync" }] },
  { group: "Compute", items: [{ key: "functions", label: "Functions", icon: "cpu" }] },
  { group: "AI", items: [{ key: "ask", label: "Ask", icon: "spark" }, { key: "memory", label: "Memory", icon: "brain" }, { key: "agents", label: "Agents and MCP", icon: "plug" }] },
  { group: "Operate", items: [{ key: "replication", label: "Replication", icon: "cluster" }, { key: "sharding", label: "Sharding", icon: "shards" }, { key: "cluster", label: "Metrics", icon: "chart" }, { key: "users", label: "Users", icon: "users", admin: true }, { key: "admin", label: "Admin", icon: "gear" }] },
];
export function viewTitle(key) { for (const g of NAV) for (const i of g.items) if (i.key === key) return i.label; return key; }
export function navigate(key) { location.hash = `#${key}`; }
