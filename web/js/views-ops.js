// Operational views: streams, storage, sync, compute, cluster, users, admin.

import { OfflineStore } from "../vendor/mmdb-client.js";
import { views, call, db, el, btn, chip, card, field, toggle, table, docTable, kpi, jsonView, jsonEditor, jsonDialog, confirmDialog, infoDialog, openModal, closeModal, errorBox, notice, loading, skeleton, empty, setStatus, toast, copyText, parseJson, fmtJson, short, formatBytes, formatNumber, listCollections, collectionSelect, dbState, navigate, isAdmin, isStatus, server, prefs, savePrefs, applyTheme, ACCENTS, getSession, setSession, requestLog, describeError, icon, timeAgo, head, statusDot } from "./core.js";
import { opChip } from "./views-data.js";


// ------------------------------------------------------------ changes

views.changes = (root) => {
  root.appendChild(head("Change stream", "A durable, resumable feed of committed changes over server-sent events. Leave since empty to tail from now, use 0 for everything retained, or an RFC 3339 instant to replay."));
  const since = el("input", { id: "ch-since", placeholder: "empty = now, 0 = all retained, or 2026-12-22T10:00:00Z" });
  const collF = el("input", { id: "ch-coll", placeholder: "collection (optional)" });
  const log = el("div", { class: "log" }); const status = el("span", { class: "muted" }, "Stopped");
  let stop = null; let paused = false; let n = 0; const buffer = [];
  const addItem = (c) => {
    n++;
    log.prepend(el("div", { class: "log-item" }, el("div", { class: "log-head" }, opChip(c.op), el("code", {}, c.collection), el("span", { class: "mono" }, short(c.id, 60)), el("span", { class: "muted" }, c.time && c.time.$date || "")), c.doc ? el("details", {}, el("summary", {}, "document"), jsonView(c.doc)) : null));
    while (log.children.length > 200) log.lastChild.remove();
    status.textContent = `${n} change(s) received`;
  };
  const start = () => {
    if (stop) stop();
    n = 0; log.textContent = ""; status.textContent = "Connected, waiting for changes";
    const s = since.value.trim() === "" ? null : since.value.trim();
    const collName = collF.value.trim() ? qualify(collF.value.trim()) : undefined;
    stop = db.changes(s, (c) => { if (paused) buffer.push(c); else addItem(c); }, collName, (e) => { status.textContent = `Stream error: ${describeError(e)}`; });
  };
  const pauseBtn = btn("Pause", () => { paused = !paused; pauseBtn.textContent = paused ? "Resume" : "Pause"; if (!paused) buffer.splice(0).forEach(addItem); });
  root.appendChild(card(null, el("div", { class: "stack" }, el("div", { class: "grid-2" }, field("Since", since), field("Collection", collF)), el("div", { class: "row" }, btn("Start tailing", start, { kind: "primary", icon: "play" }), pauseBtn, btn("Stop", () => { if (stop) stop(); stop = null; status.textContent = "Stopped"; }), status))));
  root.appendChild(card("Changes", log));
  root.addEventListener("view-leave", () => { if (stop) stop(); });
};
const qualify = (name) => (name.includes(".") || !server.databasesAvailable ? name : `${dbState.current}.${name}`);

// ------------------------------------------------------------ live

views.live = (root) => {
  root.appendChild(head("Live pipelines", "Register a query by name and the server keeps its result current: a snapshot first, then deltas as commits happen. Persisted live pipelines double as materialized views."));
  const name = el("input", { id: "lv-name", value: "rich-users" });
  const req = jsonEditor({ id: "lv-req", value: { find: "users", filter: { age: { $gte: 30 } }, sort: { name: 1 } }, rows: 6 });
  const persist = el("input", { type: "checkbox", id: "lv-persist" });
  const snap = el("div"); const deltas = el("div", { class: "log" }); const status = el("span", { class: "muted" }, "Not subscribed");
  const listBox = el("div");
  let stop = null; let current = new Map();
  const renderSnap = () => setStatus(snap, docTable([...current.values()]));
  const subscribe = () => {
    if (stop) stop();
    try {
      const request = req.parse("Request");
      if (server.databasesAvailable && request && request.db === undefined) request.db = dbState.current;
      deltas.textContent = ""; current = new Map(); status.textContent = "Subscribing";
      stop = db.live(name.value.trim(), persist.checked ? { request, persist: true } : request, (ev, data) => {
        if (ev === "snapshot") { current = new Map((data.docs || []).map((d) => [JSON.stringify(d._id ?? d), d])); renderSnap(); status.textContent = `Snapshot of ${current.size}; listening for deltas`; refreshList(); }
        else {
          for (const d of Array.isArray(data) ? data : data.deltas || [data]) {
            if (d.kind === "remove") current.delete(d.key); else if (d.doc) current.set(d.key, d.doc);
            deltas.prepend(el("div", { class: "log-item" }, el("div", { class: "log-head" }, chip(d.kind, d.kind === "remove" ? "bad" : d.kind === "add" ? "ok" : "warn"), el("code", {}, d.key), el("span", { class: "muted" }, new Date().toLocaleTimeString())), d.doc ? jsonView(d.doc) : null));
          }
          renderSnap();
        }
      }, (e) => { status.textContent = `Stream error: ${describeError(e)}`; });
    } catch (e) { toast(describeError(e), "bad"); }
  };
  const refreshList = async () => {
    try {
      const r = await call({ live: "list" }); const items = r.live || r.pipelines || r.items || [];
      setStatus(listBox, table(["Name", "Mode", "Request", ""], items.map((p) => [el("code", {}, p.name), p.persist ? chip("persisted", "ok") : chip("in memory"), el("span", { class: "cell-json" }, short(p.request, 100)),
        btn("Drop", async () => { if (await confirmDialog("Drop live pipeline", `Drop "${p.name}"?`, "Drop")) { try { await call({ live: "drop", name: p.name }); toast("Dropped"); refreshList(); } catch (e) { toast(describeError(e), "bad"); } } }, { size: "small", kind: "danger" })]), { emptyText: "No live pipelines registered" }));
    } catch (e) { setStatus(listBox, errorBox(e)); }
  };
  root.appendChild(card(null, el("div", { class: "stack" }, el("div", { class: "grid-2" }, field("Name", name), toggle("Persist as a materialized view", persist)), field("Request (find or aggregate)", req.el), el("div", { class: "row" }, btn("Subscribe", subscribe, { kind: "primary", icon: "play" }), btn("Unsubscribe", () => { if (stop) stop(); stop = null; status.textContent = "Unsubscribed"; }), status))));
  root.appendChild(el("div", { class: "grid-2" }, card("Current result", snap), card("Deltas", deltas)));
  root.appendChild(card("Registered live pipelines", listBox, [btn("Refresh", refreshList, { icon: "refresh", size: "small" })]));
  refreshList();
  root.addEventListener("view-leave", () => { if (stop) stop(); });
};

// ------------------------------------------------------------ key-value

views.kv = (root) => {
  root.appendChild(head("Key-value", "Byte-keyed collections with optional per-item TTL. Values can be any JSON. Ordered range scans by key prefix."));
  const coll = el("input", { id: "kv-coll", value: localStorage.getItem("mmdb-ui-kv") || "cache" });
  coll.addEventListener("change", () => { localStorage.setItem("mmdb-ui-kv", coll.value); scan(); });
  const key = el("input", { id: "kv-key", placeholder: "session:abc" }); const ttl = el("input", { id: "kv-ttl", placeholder: "30m (optional)" });
  const value = jsonEditor({ id: "kv-value", value: { uid: "u1" }, rows: 3 });
  const out = el("div"); const scanOut = el("div");
  const from = el("input", { id: "kv-from", placeholder: "from (inclusive)" }); const to = el("input", { id: "kv-to", placeholder: "to (exclusive)" }); const limit = el("input", { id: "kv-limit", type: "number", value: "50" });
  const act = (fn) => async () => { try { setStatus(out, await fn()); } catch (e) { setStatus(out, errorBox(e)); } };
  const scan = async () => {
    setStatus(scanOut, skeleton(3));
    try {
      const r = await call({ scan: coll.value, from: from.value || undefined, to: to.value || undefined, limit: Number(limit.value) || 50 });
      const items = r.items || [];
      setStatus(scanOut, table(["Key", "Value", ""], items.map((it) => [el("code", {}, short(it.key, 60)), el("span", { class: "cell-json" }, short(it.value, 100)), el("div", { class: "row tight" }, btn("Load", () => { key.value = typeof it.key === "string" ? it.key : JSON.stringify(it.key); value.value = it.value; }, { size: "small" }), btn("Delete", async () => { try { await call({ del: coll.value, key: it.key }); scan(); } catch (e) { toast(describeError(e), "bad"); } }, { size: "small", kind: "danger" }))]), { emptyText: "No keys in range" }));
    } catch (e) { setStatus(scanOut, errorBox(e)); }
  };
  root.appendChild(el("div", { class: "grid-side" },
    card("Scan", el("div", { class: "stack" }, el("div", { class: "grid-4" }, field("Collection", coll), field("From", from), field("To", to), field("Limit", limit)), el("div", { class: "row" }, btn("Scan", scan, { kind: "primary", icon: "search" })), scanOut)),
    card("Get, put, delete", el("div", { class: "stack" }, field("Key", key), field("TTL", ttl), field("Value (JSON)", value.el),
      el("div", { class: "row" }, btn("Put", act(async () => { const r = await call({ put: coll.value, key: key.value, value: value.parse("Value") ?? null, ttl: ttl.value.trim() || undefined }); scan(); return jsonView(r); }), { kind: "primary" }), btn("Get", act(async () => jsonView(await call({ get: coll.value, key: key.value })))), btn("Delete", act(async () => { const r = await call({ del: coll.value, key: key.value }); scan(); return jsonView(r); }), { kind: "danger" })), out))));
  scan();
};

// ------------------------------------------------------------ blobs

views.blobs = (root) => {
  root.appendChild(head("Blobs", "Content-addressed binary objects, stored once and streamed. Upload a file, then attach its reference to a document; the engine counts references and removes unreferenced blobs during maintenance."));
  const file = el("input", { type: "file", id: "bl-file" }); const out = el("div");
  const recentKey = "mmdb-ui-blobs"; const recent = (() => { try { return JSON.parse(localStorage.getItem(recentKey) || "[]"); } catch { return []; } })();
  const recentBox = el("div");
  const renderRecent = () => setStatus(recentBox, table(["File", "Hash", { label: "Bytes", num: true }, "When", ""], recent.map((b) => [el("code", {}, b.name), el("code", { title: b.hash }, b.hash.slice(0, 16) + "..."), formatNumber(b.len), b.at ? new Date(b.at).toLocaleString() : "", el("div", { class: "row tight" }, el("a", { class: "btn small", href: `${db.baseUrl()}/v1/blobs/${b.hash}`, target: "_blank", rel: "noopener" }, "Download"), btn("Attach", () => attach(b), { size: "small" }), btn("Copy ref", () => copyText(JSON.stringify({ $blob: { hash: b.hash, len: b.len } })), { size: "small", icon: "copy" }))]), { emptyText: "No uploads yet in this browser" }));
  const attach = (b) => {
    const coll = el("input", { placeholder: "collection", value: localStorage.getItem("mmdb-ui-coll") || "files" }); const id = el("input", { placeholder: "document id (JSON or text)" }); const fieldName = el("input", { placeholder: "field", value: "data" }); const err = el("div");
    openModal(`Attach ${b.name}`, el("div", { class: "stack" }, field("Collection", coll), field("Document id (upsert)", id), field("Field", fieldName), err), [btn("Cancel", closeModal), btn("Attach", async () => { try { let did = id.value.trim(); try { did = JSON.parse(did); } catch { /* text id */ } const r = await call({ updateOne: coll.value, filter: { _id: did }, patch: { $set: { [fieldName.value]: { $blob: { hash: b.hash, len: b.len } }, filename: b.name } }, upsert: true }); toast(`Attached (matched ${r.matched}${r.upsertedId !== undefined ? ", inserted" : ""})`); closeModal(); } catch (e) { setStatus(err, errorBox(e)); } }, { kind: "primary" })]);
  };
  const upload = async () => {
    const f = file.files && file.files[0]; if (!f) { setStatus(out, errorBox("Choose a file first")); return; }
    setStatus(out, loading(`Uploading ${f.name}`));
    try {
      const r = await db.blobs.put(f);
      recent.unshift({ name: f.name, hash: r.$blob.hash, len: r.$blob.len, at: Date.now() }); recent.splice(50); localStorage.setItem(recentKey, JSON.stringify(recent));
      setStatus(out, el("div", { class: "row" }, chip("uploaded", "ok"), el("code", {}, r.$blob.hash), el("span", { class: "muted" }, formatBytes(r.$blob.len)))); renderRecent();
    } catch (e) { setStatus(out, errorBox(e)); }
  };
  root.appendChild(card("Upload", el("div", { class: "stack" }, el("div", { class: "row" }, file, btn("Upload", upload, { kind: "primary", icon: "up" })), out)));
  root.appendChild(card("Recent uploads", recentBox));
  renderRecent();
};

// ------------------------------------------------------------ offline sync

views.sync = (root) => {
  root.appendChild(head("Offline replica", "This browser holds a replica of a mergeable collection. Edit while offline, query it locally with filters and pipelines, then sync: your operations are pushed, the server's are pulled, and both sides converge by the same CRDT rules."));
  let coll = localStorage.getItem("mmdb-ui-sync-coll") || "";
  const store = new OfflineStore({ storage: localStorage, key: "mmdb-ui-offline" });
  let offline = false;
  const sel = el("select", { id: "sy-coll", "aria-label": "Mergeable collection" });
  const full = () => qualify(coll);
  const loadColls = async () => {
    try {
      const cols = (await listCollections()).filter((c) => c.mergeable);
      sel.textContent = "";
      if (!cols.length) sel.appendChild(el("option", { value: "" }, "No mergeable collections in this database"));
      for (const c of cols) sel.appendChild(el("option", { value: c.short }, c.short));
      if (cols.some((c) => c.short === coll)) sel.value = coll; else coll = sel.value;
      render();
    } catch (e) { toast(describeError(e), "bad"); }
  };
  sel.addEventListener("change", () => { coll = sel.value; localStorage.setItem("mmdb-ui-sync-coll", coll); render(); });
  const offBtn = btn("Online", () => { offline = !offline; offBtn.setAttribute("aria-pressed", String(offline)); offBtn.textContent = offline ? "Offline" : "Online"; offBtn.title = offline ? "Click to go online" : "Click to simulate going offline"; render(); }, { pressed: "false", title: "Click to simulate going offline" });
  const localBox = el("div"); const serverBox = el("div"); const status = el("span", { class: "muted" });
  const qfilter = el("input", { id: "sy-filter", value: "{}" }); const qpipe = jsonEditor({ id: "sy-pipe", value: [{ $group: { _id: null, n: { $count: {} } } }], rows: 4 }); const qout = el("div");
  const setStatusText = () => { status.textContent = `actor ${store.actor.slice(0, 8)}, ${store.pending()} pending op(s), ${offline ? "offline" : "online"}`; };
  const render = async () => {
    setStatusText();
    if (!coll) { setStatus(localBox, empty("Choose a mergeable collection (create one in Collections with the mergeable option)")); setStatus(serverBox, empty("")); return; }
    const local = store.collection(full()).find({}, { sort: { _id: 1 } });
    setStatus(localBox, docTable(local, { actions: (d) => [
      btn("Patch", () => jsonDialog("Patch locally (update operators)", { $set: {}, $inc: {}, $addToSet: {} }, "Apply", async (patch) => { store.collection(full()).update({ _id: d._id }, patch); render(); }), { size: "small" }),
      btn("Delete", () => { store.collection(full()).delete({ _id: d._id }); render(); }, { size: "small", kind: "danger" })] }));
    if (offline) { setStatus(serverBox, notice("Offline: the server copy is not fetched. Edits queue locally.", "warn")); return; }
    try {
      const srv = await call({ find: coll, sort: { _id: 1 }, limit: 500 });
      const same = JSON.stringify(normalize(srv.docs)) === JSON.stringify(normalize(local));
      setStatus(serverBox, el("div", { class: "stack" }, same ? chip("converged: identical to local", "ok") : chip("differs from local, sync to converge", "warn"), docTable(srv.docs)));
    } catch (e) { setStatus(serverBox, errorBox(e)); }
  };
  const normalize = (docs) => docs.map((d) => Object.fromEntries(Object.keys(d).sort().map((k) => [k, Array.isArray(d[k]) ? [...d[k]].sort() : d[k]])));
  const doSync = async () => {
    if (offline) { toast("You are offline; go online first", "bad"); return; }
    try { const r = await store.sync(db, [full()]); toast(`Synced: pushed ${r.pushed}, pulled ${r.pulled}`); render(); } catch (e) { toast(describeError(e), "bad"); }
  };
  const runLocal = (mode) => { try { const c = store.collection(full()); const res = mode === "find" ? c.find(parseJson(qfilter.value, "Filter") || {}) : c.aggregate(qpipe.parse("Pipeline") || []); setStatus(qout, res.length && res.every((d) => d && typeof d === "object") ? docTable(res) : jsonView(res)); } catch (e) { setStatus(qout, errorBox(e)); } };
  store.onChange(setStatusText);
  root.appendChild(card(null, el("div", { class: "row" }, field("Mergeable collection", sel), offBtn, btn("Insert locally", () => jsonDialog("Insert locally", { title: "written offline", done: false, tags: [] }, "Insert", async (doc) => { store.collection(full()).insert(doc); render(); }), { icon: "plus" }), btn("Sync now", doSync, { kind: "primary", icon: "sync" }), btn("Reset replica", async () => { if (await confirmDialog("Reset local replica", "Discard the local replica and pending operations in this browser?", "Reset")) { store.reset(); render(); } }, { kind: "ghost" }), status)));
  root.appendChild(el("div", { class: "grid-2" }, card("Local replica (this browser)", localBox), card("Server copy", serverBox)));
  root.appendChild(card("Query the local replica (works offline)", el("div", { class: "stack" }, el("div", { class: "row" }, field("Filter", qfilter), btn("Find locally", () => runLocal("find"), { icon: "search" })), field("Pipeline", qpipe.el), el("div", { class: "row" }, btn("Aggregate locally", () => runLocal("aggregate"), { icon: "play" })), qout)));
  loadColls();
  root.addEventListener("db-changed", loadColls);
};

// ------------------------------------------------------------ functions

function echoModuleBase64() {
  const leb = (v, o) => { for (;;) { const b = v & 127; v >>>= 7; if (!v) { o.push(b); return; } o.push(b | 128); } };
  const sec = (id, body, o) => { o.push(id); leb(body.length, o); o.push(...body); };
  const m = [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
  sec(1, [2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 1, 0x7e], m); sec(3, [2, 0, 1], m); sec(5, [1, 0, 1], m);
  const g = [1, 0x7f, 1, 0x41]; leb(1024, g); g.push(0x0b); sec(6, g, m);
  const ex = [3]; for (const [n, k, i] of [["memory", 2, 0], ["alloc", 0, 0], ["run", 0, 1]]) { leb(n.length, ex); ex.push(...new TextEncoder().encode(n)); ex.push(k, i); } sec(7, ex, m);
  const a = [0, 0x23, 0, 0x23, 0, 0x20, 0, 0x6a, 0x24, 0, 0x0b], r = [0, 0x20, 0, 0xad, 0x42, 32, 0x86, 0x20, 1, 0xad, 0x84, 0x0b];
  const c = [2]; for (const b of [a, r]) { leb(b.length, c); c.push(...b); } sec(10, c, m);
  return btoa(String.fromCharCode(...m));
}
function bytesToBase64(buf) { let s = ""; const b = new Uint8Array(buf); for (let i = 0; i < b.length; i += 0x8000) s += String.fromCharCode(...b.subarray(i, i + 0x8000)); return btoa(s); }

views.functions = (root) => {
  root.appendChild(head("Functions and triggers", "WebAssembly modules run beside the data in a sandbox with fuel and memory limits: call them directly, use them as a $fn pipeline stage, or fire them from triggers on inserts, updates and deletes."));
  const list = el("div"); const trigList = el("div");
  const fname = el("input", { id: "fn-name", value: "echo" });
  const refresh = async () => {
    setStatus(list, skeleton(2));
    try { const r = await call({ listFunctions: true }); const fs = r.functions || []; setStatus(list, table(["Name", { label: "Bytes", num: true }, "Hash", "Limits", ""], fs.map((f) => [el("code", {}, f.name), formatNumber(f.len), el("code", { title: f.hash }, (f.hash || "").slice(0, 16) + "..."), f.fuel ? chip(`fuel ${formatNumber(f.fuel)}`) : chip("default fuel"), el("div", { class: "row tight" }, btn("Use", () => { fname.value = f.name; }, { size: "small" }), btn("Drop", async () => { if (await confirmDialog("Drop function", `Drop function ${f.name}?`, "Drop")) { try { await call({ dropFunction: f.name }); refresh(); } catch (e) { toast(describeError(e), "bad"); } } }, { size: "small", kind: "danger" }))]), { emptyText: "No functions registered" })); }
    catch (e) { setStatus(list, errorBox(e)); }
    try { const r = await call({ listTriggers: true }); const ts = r.triggers || []; setStatus(trigList, table(["Trigger", "Collection", "Function or webhook", "Events", ""], ts.map((t) => [el("code", {}, t.name), el("code", {}, t.collection), t.webhook ? el("span", { class: "row tight" }, chip("webhook", "warn"), el("code", { title: t.webhook }, short(t.webhook, 40))) : el("code", {}, t.function), el("span", { class: "row tight" }, (t.on || []).length ? t.on.map((o) => chip(o)) : chip("all events")), btn("Drop", async () => { if (await confirmDialog("Drop trigger", `Drop trigger ${t.name}?`, "Drop")) { try { await call({ dropTrigger: t.name }); refresh(); } catch (e) { toast(describeError(e), "bad"); } } }, { size: "small", kind: "danger" })]), { emptyText: "No triggers" })); }
    catch (e) { setStatus(trigList, errorBox(e)); }
  };
  const upName = el("input", { id: "fn-upname", value: "echo" }); const upFile = el("input", { type: "file", id: "fn-file", accept: ".wasm" }); const fuel = el("input", { id: "fn-fuel", type: "number", placeholder: "default 50M" }); const upOut = el("div");
  let pendingB64 = null;
  const register = async () => {
    try {
      let b64 = pendingB64;
      if (upFile.files && upFile.files[0]) b64 = bytesToBase64(await upFile.files[0].arrayBuffer());
      if (!b64) throw new Error("Choose a .wasm file or load the echo example");
      const req = { createFunction: upName.value.trim(), wasm: { $bytes: b64 } }; if (fuel.value) req.fuel = Number(fuel.value);
      const r = await call(req); setStatus(upOut, el("div", { class: "row" }, chip("registered", "ok"), el("code", {}, r.function && r.function.name || upName.value))); pendingB64 = null; refresh();
    } catch (e) { setStatus(upOut, errorBox(e)); }
  };
  const finput = jsonEditor({ id: "fn-input", value: { hello: "world", n: [1, 2, 3] }, rows: 4 }); const callOut = el("div");
  const callFn = async () => { try { const t0 = performance.now(); const r = await call({ callFunction: fname.value.trim(), input: finput.parse("Input") ?? null }); setStatus(callOut, el("div", { class: "stack" }, el("span", { class: "muted" }, `${(performance.now() - t0).toFixed(1)} ms`), jsonView(r.output))); } catch (e) { setStatus(callOut, errorBox(e)); } };
  const tName = el("input", { id: "tr-name", value: "audit" }); const tColl = el("input", { id: "tr-coll", value: localStorage.getItem("mmdb-ui-coll") || "users" }); const tFn = el("input", { id: "tr-fn", value: "echo", placeholder: "function name" }); const tHook = el("input", { id: "tr-webhook", placeholder: "https://example.com/hooks/mmdb" }); const tOn = el("input", { id: "tr-on", value: "insert,update", placeholder: "insert,update,delete (empty = all)" }); const tOut = el("div");
  const createTrigger = async () => {
    try {
      const on = tOn.value.split(",").map((s) => s.trim()).filter(Boolean);
      const req = { createTrigger: tName.value.trim(), collection: tColl.value.trim(), on };
      if (tHook.value.trim()) req.webhook = tHook.value.trim(); else req.function = tFn.value.trim();
      if (!req.webhook && !req.function) throw new Error("Give a function name or a webhook URL");
      await call(req); setStatus(tOut, chip("trigger created", "ok")); refresh();
    } catch (e) { setStatus(tOut, errorBox(e)); }
  };
  const runTriggers = async () => { try { const r = await call({ runTriggers: true, since: 0 }); setStatus(tOut, el("div", { class: "row" }, chip(`fired ${r.fired}`, "ok"), el("span", { class: "muted" }, `up to ts ${r.last}`))); } catch (e) { setStatus(tOut, errorBox(e)); } };
  root.appendChild(card("Functions", list, [btn("Refresh", refresh, { icon: "refresh", size: "small" })]));
  root.appendChild(el("div", { class: "grid-2" },
    card("Register a module", el("div", { class: "stack" }, el("div", { class: "grid-2" }, field("Name", upName), field("Fuel budget", fuel)), field(".wasm file (exports memory, alloc, run)", upFile), el("div", { class: "row" }, btn("Load echo example", () => { pendingB64 = echoModuleBase64(); setStatus(upOut, chip("echo example loaded; click Register", "ok")); }), btn("Register", register, { kind: "primary", icon: "up" })), upOut)),
    card("Call a function", el("div", { class: "stack" }, field("Function", fname), field("Input (JSON)", finput.el), el("div", { class: "row" }, btn("Call", callFn, { kind: "primary", icon: "play" })), callOut))));
  root.appendChild(card("Triggers", el("div", { class: "stack" }, trigList, el("div", { class: "grid-4" }, field("Trigger name", tName), field("Collection", tColl), field("Function", tFn, "WASM function to call"), field("Events", tOn)), field("Webhook URL (instead of a function)", tHook, "the server POSTs {trigger, collection, id, op, doc, ts} with a 5 s timeout; agents and services react to changes this way"), el("div", { class: "row" }, btn("Create trigger", createTrigger, { kind: "primary", icon: "plus" })), tOut), [btn("Run triggers now", runTriggers, { size: "small", icon: "play" })]));
  refresh();
};

// ------------------------------------------------------------ users

const ROLE_OPTIONS = ["admin", "writer", "reader"];
views.users = (root) => {
  root.appendChild(head("Users", "Accounts that sign in to this server. Roles map to the server's access rules: admin can do everything, writer reads and writes data, reader only reads. Sessions last 24 hours of inactivity.", [btn("New user", () => openUser(), { icon: "plus", kind: "primary" })]));
  const list = el("div", {}, skeleton(3));
  if (!server.authAvailable) { setStatus(list, notice("This server build has no user accounts endpoint; access is controlled by bearer tokens or an auth file.", "warn")); root.appendChild(card("Users", list)); return; }
  const refresh = async () => {
    try {
      const users = await db.auth.users();
      const me = getSession().user;
      setStatus(list, table(["User", "Roles", "Created", ""], users.map((u) => [el("span", { class: "strong" }, u.name, me && me.name === u.name ? chip("you", "info") : null), el("span", { class: "row tight" }, (u.roles || []).map((r) => chip(r, r === "admin" ? "warn" : "neutral"))), u.createdAt ? new Date(u.createdAt).toLocaleString() : "", el("div", { class: "row tight" }, btn("Edit", () => openUser(u), { size: "small", icon: "edit" }), btn("Delete", async () => { if (await confirmDialog("Delete user", `Delete user ${u.name}?`, "Delete")) { try { await db.auth.deleteUser(u.name); toast("Deleted"); refresh(); } catch (e) { toast(describeError(e), "bad"); } } }, { size: "small", kind: "danger" }))]), { emptyText: "No users" }));
    } catch (e) { setStatus(list, isStatus(e, 403) ? notice("Only administrators can manage users.", "warn") : errorBox(e)); }
  };
  const openUser = (u) => {
    const name = el("input", { id: "us-name", value: u ? u.name : "", disabled: !!u, autocomplete: "off" });
    const pw = el("input", { id: "us-pw", type: "password", autocomplete: "new-password", placeholder: u ? "leave empty to keep" : "" });
    const roles = ROLE_OPTIONS.map((r) => ({ r, box: el("input", { type: "checkbox", id: `us-role-${r}`, checked: u ? (u.roles || []).includes(r) : r === "reader" }) }));
    const err = el("div");
    openModal(u ? `Edit ${u.name}` : "New user", el("div", { class: "stack" }, field("Name", name), field("Password", pw), el("div", { class: "row" }, roles.map(({ r, box }) => toggle(r, box))), err), [btn("Cancel", closeModal), btn(u ? "Save" : "Create", async () => {
      try {
        const rs = roles.filter((x) => x.box.checked).map((x) => x.r);
        if (u) { const patch = { roles: rs }; if (pw.value) patch.password = pw.value; await db.auth.updateUser(u.name, patch); }
        else { if (!name.value.trim() || !pw.value) throw new Error("Name and password are required"); await db.auth.createUser(name.value.trim(), pw.value, rs); }
        toast(u ? "Saved" : "User created"); closeModal(); refresh();
      } catch (e) { setStatus(err, errorBox(e)); }
    }, { kind: "primary" })]);
  };
  root.appendChild(card("Accounts", list, [btn("Refresh", refresh, { icon: "refresh", size: "small" })]));
  refresh();
};

// ------------------------------------------------------------ admin

views.admin = (root) => {
  root.appendChild(head("Admin", "Integrity verification, maintenance (TTL sweep, log trimming, blob garbage collection, time-series retention), databases, appearance, and the log of every request this console sent."));
  const out = el("div"); const logBox = el("div");
  const act = (req, label) => async () => { setStatus(out, loading(label)); try { const t0 = performance.now(); const r = await call({ ...req, db: null }); setStatus(out, el("div", { class: "stack" }, el("span", { class: "muted" }, `${label}: ${(performance.now() - t0).toFixed(0)} ms`), jsonView(r))); } catch (e) { setStatus(out, errorBox(e)); } };
  const renderLog = () => setStatus(logBox, table(["Time", "Status", { label: "ms", num: true }, "Request", "Error"], requestLog.slice(0, 100).map((r) => [el("span", { class: "mono" }, r.at.toLocaleTimeString()), r.ok ? chip("ok", "ok") : chip("error", "bad"), r.ms.toFixed(1), el("span", { class: "cell-json" }, short(r.req, 120)), el("span", { class: "muted" }, r.error || "")]), { emptyText: "No requests yet" }));
  // appearance
  const modeSel = el("select", { id: "ap-mode" }, ["system", "light", "dark"].map((m) => el("option", { value: m, selected: prefs.mode === m }, m)));
  const accentRow = el("div", { class: "swatches" }, ACCENTS.map((a) => el("button", { type: "button", class: "swatch", dataset: { accent: a }, title: a, "aria-pressed": String(prefs.accent === a), onclick: () => { savePrefs({ accent: a }); applyTheme(); accentRow.querySelectorAll(".swatch").forEach((s) => s.setAttribute("aria-pressed", String(s.dataset.accent === a))); } }, el("span", { class: "swatch-dot" }), a)));
  const density = el("select", { id: "ap-density" }, ["comfortable", "compact"].map((m) => el("option", { value: m, selected: prefs.density === m }, m)));
  const fontSize = el("select", { id: "ap-font" }, [["s", "small"], ["m", "medium"], ["l", "large"]].map(([v, l]) => el("option", { value: v, selected: prefs.fontSize === v }, l)));
  modeSel.addEventListener("change", () => { savePrefs({ mode: modeSel.value }); applyTheme(); });
  density.addEventListener("change", () => { savePrefs({ density: density.value }); applyTheme(); });
  fontSize.addEventListener("change", () => { savePrefs({ fontSize: fontSize.value }); applyTheme(); });
  const showSys = el("input", { type: "checkbox", id: "ap-sys", checked: !!prefs.showSystem });
  showSys.addEventListener("change", () => { savePrefs({ showSystem: showSys.checked }); dispatchEvent(new CustomEvent("mmdb:db", { detail: dbState.current })); });
  const url = el("input", { id: "ap-url", value: prefs.url });
  root.appendChild(el("div", { class: "grid-2" },
    card("Server", el("div", { class: "stack" }, el("div", { class: "row" }, btn("Ping", act({ ping: true }, "Ping")), btn("Verify checksums", act({ verify: true }, "Verify")), btn("Run maintenance", act({ maintenance: true }, "Maintenance"), { icon: "bolt" })), out)),
    card("Appearance", el("div", { class: "stack" }, el("div", { class: "grid-2" }, field("Mode", modeSel), field("Density", density), field("Font size", fontSize)), field("Accent", accentRow), toggle("Show the _system database and internal collections (admins)", showSys)))));
  root.appendChild(card("Connection", el("div", { class: "stack" }, el("div", { class: "row" }, field("Server URL", url), btn("Save and reload", () => { savePrefs({ url: url.value.replace(/\/+$/, "") }); location.reload(); }, { kind: "primary" })), el("span", { class: "muted" }, "The console talks to its own origin by default; point it at another mmdb server to administer it (that server must allow cross-origin requests)."))));
  root.appendChild(card("Request log", logBox, [btn("Refresh", renderLog, { icon: "refresh", size: "small" })]));
  renderLog();
};

// ------------------------------------------------------------ AI: ask

const AI_UNAVAILABLE = (e) => isStatus(e, 501) || (e && e.code === "unsupported") || (isStatus(e, 400) && /unknown request/i.test(e.message || ""));
function aiNotice(e, what) {
  if (AI_UNAVAILABLE(e)) return notice(`${what} is not available on this server: no AI provider is configured. Start the server with an AI provider (see Agents and MCP for the environment variables) or upgrade to a build that includes the AI crate.`, "warn");
  return errorBox(e);
}
const ASK_HISTORY_KEY = "mmdb-ui-ask-history";
function askHistory() { try { return JSON.parse(localStorage.getItem(ASK_HISTORY_KEY) || "[]"); } catch { return []; } }
function pushAskHistory(entry) { const h = [entry, ...askHistory().filter((x) => x.q !== entry.q)].slice(0, 30); try { localStorage.setItem(ASK_HISTORY_KEY, JSON.stringify(h)); } catch { /* storage may be unavailable */ } }

views.ask = (root) => {
  root.appendChild(head("Ask", "Ask a question in plain language. The server's model reads the shapes of your collections, runs request documents against the current database, and answers. Every query it ran is shown, so the answer is auditable. Read-only unless you allow writes."));
  const q = el("textarea", { id: "ask-q", rows: 3, placeholder: "Which customers spent the most in the last 30 days, and what did they buy?" });
  const readonly = el("input", { type: "checkbox", id: "ask-readonly", checked: true });
  const steps = el("input", { id: "ask-steps", type: "number", value: "6", min: "1", max: "20" });
  const asOf = el("input", { id: "ask-asof", type: "datetime-local" });
  const scope = el("div", { class: "row wrap", id: "ask-scope" });
  const provider = el("select", { id: "ask-provider", "aria-label": "Provider" }, el("option", { value: "" }, "Server default"));
  const model = el("input", { id: "ask-model", placeholder: "provider default", list: "ask-models", autocomplete: "off" });
  const modelList = el("datalist", { id: "ask-models" });
  const provInfo = el("span", { class: "muted" });
  let providers = [];
  const MODEL_HINTS = { anthropic: ["claude-opus-5-6", "claude-sonnet-5-6", "claude-haiku-5-5"], deepseek: ["deepseek-chat", "deepseek-reasoner"], openai: ["gpt-4.1", "gpt-4.1-mini", "o4-mini"], groq: ["llama-3.3-70b-versatile", "openai/gpt-oss-120b"], openrouter: ["deepseek/deepseek-chat", "anthropic/claude-sonnet-4.5"], mistral: ["mistral-large-latest", "mistral-small-latest"], gemini: ["gemini-2.5-flash", "gemini-2.5-pro"], ollama: ["llama3.1", "qwen2.5", "mistral"] };
  const renderModelHints = () => { const p = providers.find((x) => x.id === provider.value) || providers.find((x) => x.default); modelList.textContent = ""; const hints = new Set(p ? [p.model, ...(MODEL_HINTS[p.id] || MODEL_HINTS[p.kind] || [])] : []); for (const h of hints) if (h) modelList.appendChild(el("option", { value: h })); model.placeholder = p ? `default: ${p.model}` : "provider default"; };
  const loadProviders = async () => {
    try {
      const s = await call({ stats: true }); providers = (s.ai && s.ai.askProviders) || [];
      provider.textContent = ""; provider.appendChild(el("option", { value: "" }, providers.length ? `Server default (${(providers.find((p) => p.default) || providers[0]).id})` : "No provider configured"));
      for (const p of providers) provider.appendChild(el("option", { value: p.id }, `${p.id} (${p.model})`));
      const want = localStorage.getItem("mmdb-ui-ask-provider"); if (want && providers.some((p) => p.id === want)) provider.value = want;
      setStatus(provInfo, providers.length ? null : el("span", {}, "No language model is configured. ", isAdmin() ? el("a", { href: "#agents" }, "Add a provider under Agents and MCP.") : "Ask an administrator to add one under Agents and MCP."));
      renderModelHints();
    } catch (e) { setStatus(provInfo, errorBox(e)); }
  };
  provider.addEventListener("change", () => { localStorage.setItem("mmdb-ui-ask-provider", provider.value); model.value = ""; renderModelHints(); });
  const out = el("div", { class: "stack" });
  const hist = el("div");
  const chosen = new Set();
  const renderScope = async () => {
    try {
      const cols = await listCollections();
      setStatus(scope, el("span", {}, ...cols.map((c) => { const b = el("button", { type: "button", class: "chip toggle-chip" + (chosen.has(c.short) ? " on" : ""), onclick: () => { chosen.has(c.short) ? chosen.delete(c.short) : chosen.add(c.short); renderScope(); } }, c.short); return b; })));
      if (!cols.length) setStatus(scope, el("span", { class: "muted" }, "No collections in this database yet."));
    } catch (e) { setStatus(scope, errorBox(e)); }
  };
  const renderHistory = () => {
    const h = askHistory();
    setStatus(hist, h.length ? el("div", { class: "stack tight" }, ...h.map((x) => el("button", { type: "button", class: "menu-item", onclick: () => { q.value = x.q; run(); } }, icon("history"), el("span", { class: "grow" }, short(x.q, 90)), el("span", { class: "muted" }, timeAgoSafe(x.at))))) : el("span", { class: "muted" }, "Questions you ask appear here."));
  };
  const renderAnswer = (r, question, ms) => {
    const stepsEl = (r.steps || []).map((st, i) => el("details", { class: "step" }, el("summary", {}, el("span", { class: "row tight" }, chip(`step ${i + 1}`), el("code", {}, short(JSON.stringify(st.request), 110)), el("span", { class: "muted" }, `${st.elapsedMs ?? st.elapsed_ms ?? "?"} ms`))), el("div", { class: "grid-2" }, el("div", { class: "stack tight" }, el("div", { class: "muted" }, "Request the model ran"), jsonView(st.request), btn("Open in Query", () => { localStorage.setItem("mmdb-ui-query-draft", JSON.stringify(st.request, null, 2)); navigate("query"); }, { size: "small" })), el("div", { class: "stack tight" }, el("div", { class: "muted" }, "Result summary"), jsonView(st.result ?? st.result_summary ?? null)))));
    const usage = r.usage && typeof r.usage === "object" ? Object.entries(r.usage).filter(([, v]) => typeof v === "number").map(([k, v]) => chip(`${k} ${formatNumber(v)}`)) : [];
    out.prepend(card(el("div", { class: "row" }, el("span", { class: "strong grow" }, question), el("span", { class: "muted" }, `${ms.toFixed(0)} ms`)), el("div", { class: "stack" }, el("div", { class: "answer" }, ...String(r.answer || "").split(/\n{2,}/).map((p) => el("p", {}, p))), el("div", { class: "row tight" }, chip(r.model || "model", "neutral"), chip(`${(r.steps || []).length} queries`), ...usage), stepsEl.length ? el("div", { class: "stack tight" }, el("div", { class: "muted" }, "Queries the model ran"), ...stepsEl) : el("span", { class: "muted" }, "The model answered without running a query.")), [btn("Copy answer", () => copyText(String(r.answer || "")), { size: "small", icon: "copy" })]));
  };
  const run = async () => {
    const question = q.value.trim(); if (!question) return;
    const pending = el("div", { class: "card" }, loading("Thinking")); out.prepend(pending);
    const t0 = performance.now();
    try {
      const req = { ask: question, readonly: readonly.checked, maxSteps: Number(steps.value) || 6 };
      if (provider.value) req.provider = provider.value;
      if (model.value.trim()) req.model = model.value.trim();
      if (chosen.size) req.collections = [...chosen];
      if (asOf.value) req.asOf = new Date(asOf.value).toISOString();
      const r = await call(req);
      pending.remove(); renderAnswer(r, question, performance.now() - t0);
      pushAskHistory({ q: question, at: Date.now() }); renderHistory();
    } catch (e) { pending.remove(); out.prepend(card("Could not answer", aiNotice(e, "Ask"))); }
  };
  q.addEventListener("keydown", (e) => { if ((e.ctrlKey || e.metaKey) && e.key === "Enter") run(); });
  root.appendChild(el("div", { class: "grid-3-1" },
    card("Question", el("div", { class: "stack" }, q, el("div", { class: "grid-4" }, field("Provider", provider), field("Model (optional override)", model), field("Max queries", steps), field("As of (time travel)", asOf)), modelList, el("div", { class: "row wrap" }, toggle("Read-only (the model may not write)", readonly), provInfo), field("Limit to collections (optional)", scope), el("div", { class: "row" }, btn("Ask (Ctrl+Enter)", run, { kind: "primary", icon: "spark" }), btn("Clear", () => { out.textContent = ""; }, { size: "small" })))),
    card("Recent questions", hist)));
  root.appendChild(out);
  renderScope(); renderHistory(); loadProviders();
  root.addEventListener("db-changed", renderScope);
};
function timeAgoSafe(ms) { try { return new Date(ms).toLocaleTimeString(); } catch { return ""; } }

// ------------------------------------------------------------ AI: memory

views.memory = (root) => {
  root.appendChild(head("Memory", "Agent memory primitives: remember text with metadata, recall by meaning (vectors when an embedding provider exists, text relevance otherwise) fused with recency, and forget. Memories live in the memories collection of the current database and can be queried like any other documents."));
  const text = el("textarea", { id: "mem-text", rows: 3, placeholder: "The customer prefers email over phone and asked for invoices in PDF." });
  const meta = jsonEditor({ id: "mem-meta", rows: 3, value: { source: "console", tags: ["preference"] } });
  const rOut = el("div");
  const remember = async () => {
    if (!text.value.trim()) { setStatus(rOut, errorBox("Type the text to remember first.")); text.focus(); return; }
    try { const r = await call({ remember: { text: text.value.trim(), metadata: meta.parse("Metadata") || undefined } }); setStatus(rOut, el("div", { class: "row" }, chip("remembered", "ok"), el("code", {}, JSON.stringify(r.id)))); text.value = ""; list(); }
    catch (e) { setStatus(rOut, aiNotice(e, "Memory")); }
  };
  const query = el("input", { id: "mem-q", placeholder: "invoices" }); const k = el("input", { id: "mem-k", type: "number", value: "10", min: "1", max: "100" }); const recency = el("input", { id: "mem-recency", value: "30d", placeholder: "half-life, e.g. 30d" });
  const filter = jsonEditor({ id: "mem-filter", rows: 2, placeholder: '{"metadata.tags": "preference"}' });
  const results = el("div");
  const recall = async () => {
    setStatus(results, loading("Recalling"));
    try {
      const req = { recall: { query: query.value.trim(), k: Number(k.value) || 10 } };
      if (recency.value.trim()) req.recall.recency = recency.value.trim();
      const f = filter.parse("Filter"); if (f && Object.keys(f).length) req.recall.filter = f;
      const r = await call(req); const ms = r.memories || [];
      setStatus(results, ms.length ? el("div", { class: "stack tight" }, ...ms.map((m) => memoryRow(m, true))) : empty("Nothing recalled for that query."));
    } catch (e) { setStatus(results, aiNotice(e, "Recall")); }
  };
  const all = el("div");
  const list = async () => {
    setStatus(all, skeleton(3));
    try { const r = await call({ find: "memories", sort: { createdAt: -1 }, limit: 50 }); const ms = r.docs || []; setStatus(all, ms.length ? el("div", { class: "stack tight" }, ...ms.map((m) => memoryRow(m, false))) : empty("No memories in this database yet.")); }
    catch (e) { setStatus(all, errorBox(e)); }
  };
  function memoryRow(m, scored) {
    return el("div", { class: "memory-row row" }, el("div", { class: "grow stack tight" }, el("div", {}, m.text), el("div", { class: "row tight muted" }, scored && typeof m.score === "number" ? chip(`score ${m.score.toFixed(3)}`, "ok") : null, m.createdAt ? el("span", {}, typeof m.createdAt === "object" && m.createdAt.$date ? timeAgo(m.createdAt.$date) : String(m.createdAt)) : null, m.metadata ? el("code", {}, short(JSON.stringify(m.metadata), 80)) : null, m.embedding ? chip("embedded") : null)), btn("Forget", async () => { if (!(await confirmDialog("Forget memory", "Remove this memory?", "Forget"))) return; try { await call({ forget: { id: m._id } }); toast("Forgotten"); list(); recallIfQuery(); } catch (e) { toast(describeError(e), "bad"); } }, { size: "small", kind: "danger" }));
  }
  const recallIfQuery = () => { if (query.value.trim()) recall(); };
  query.addEventListener("keydown", (e) => { if (e.key === "Enter") recall(); });
  root.appendChild(el("div", { class: "grid-2" },
    card("Remember", el("div", { class: "stack" }, field("Text", text), field("Metadata (JSON)", meta.el), el("div", { class: "row" }, btn("Remember", remember, { kind: "primary", icon: "plus" })), rOut)),
    card("Recall", el("div", { class: "stack" }, field("Query", query), el("div", { class: "grid-2" }, field("Top k", k), field("Recency half-life", recency)), field("Filter (optional)", filter.el), el("div", { class: "row" }, btn("Recall", recall, { kind: "primary", icon: "search" })), results))));
  root.appendChild(card("All memories (newest first)", all, [btn("Refresh", list, { size: "small", icon: "refresh" })]));
  list();
  root.addEventListener("db-changed", list);
};

// ------------------------------------------------------------ AI: agents and MCP

views.agents = (root) => {
  root.appendChild(head("Agents and MCP", "mmdb speaks the Model Context Protocol, so Claude Code, Claude Desktop and any MCP client can list databases, inspect shapes, query, search, write, read history and use memory as tools. This page shows the connection details, the tools the server exposes and the state of the AI providers."));
  const url = db.mcpUrl(); const token = getSession().token || "";
  const authHint = token ? "This session's token is used below; agents need their own token or user (create one under Users)." : "This server is in open-access mode: no token is needed.";
  const headerArg = token ? ` --header "Authorization: Bearer <token>"` : "";
  const snippets = [
    ["Claude Code", `claude mcp add --transport http mmdb ${url}${headerArg}`],
    ["Claude Desktop (claude_desktop_config.json)", JSON.stringify({ mcpServers: { mmdb: { url, ...(token ? { headers: { Authorization: "Bearer <token>" } } : {}) } } }, null, 2)],
    ["Any MCP client (Streamable HTTP)", `POST ${url}\nContent-Type: application/json${token ? "\nAuthorization: Bearer <token>" : ""}\n\n{"jsonrpc":"2.0","id":1,"method":"tools/list"}`],
    ["Local stdio (no server)", `mmdb mcp ./data            # stdio MCP over a local store\nmmdb mcp ${db.baseUrl()}   # proxy to this server's /mcp`],
  ];
  const snippetCards = snippets.map(([title, text]) => card(title, el("pre", { class: "code" }, text), [btn("Copy", () => copyText(text), { size: "small", icon: "copy" })]));
  const toolsBox = el("div", {}, skeleton(4)); const provBox = el("div", {}, skeleton(2));
  const loadTools = async () => {
    try {
      const r = await db.mcp("tools/list", {});
      const tools = (r && r.tools) || [];
      setStatus(toolsBox, tools.length ? table(["Tool", "Description", "Input"], tools.map((t) => [el("code", {}, t.name), el("span", {}, t.description || ""), el("details", {}, el("summary", {}, "schema"), jsonView(t.inputSchema || {}))]), { emptyText: "No tools" }) : empty("The MCP endpoint answered but exposes no tools."));
    } catch (e) {
      if (isStatus(e, 404) || isStatus(e, 405)) setStatus(toolsBox, notice("MCP is not enabled on this server (no /mcp endpoint). Start a build with the MCP crate, or run `mmdb mcp ./data` locally over stdio.", "warn"));
      else setStatus(toolsBox, errorBox(e));
    }
  };
  const admin = isAdmin();
  const loadProviders = async () => {
    setStatus(provBox, skeleton(3));
    try {
      const s = await call({ stats: true }); const ai = s.ai || {};
      const active = ai.askProviders || [];
      let info = null;
      if (admin) { try { info = await db.ai.providers(); } catch (e) { if (!isStatus(e, 404)) throw e; } }
      const row = (label, v) => el("div", { class: "row" }, el("span", { class: "muted", style: "min-width:12rem" }, label), v ? chip(String(v), "ok") : chip("not configured", "warn"));
      const list = active.length
        ? el("div", { class: "stack tight" }, ...active.map((p) => el("div", { class: "provider-row" + (p.default ? " default" : "") }, el("div", { class: "stack tight" }, el("div", { class: "row tight" }, el("span", { class: "strong" }, p.id), chip(p.kind, "neutral"), p.default ? chip("default", "ok") : null), el("div", { class: "mono" }, `${p.model}${p.url ? `  ·  ${p.url}` : ""}`)),
            admin && info ? el("div", { class: "row tight" }, p.default ? null : btn("Make default", async () => { try { await db.ai.setDefault(p.id); toast(`${p.id} is now the default`); loadProviders(); } catch (e) { toast(describeError(e), "bad"); } }, { size: "small" }), btn("Edit", () => openProvider(info, p), { size: "small", icon: "edit" }), info.stored.some((x) => x.id === p.id) ? btn("Remove", async () => { if (!(await confirmDialog("Remove provider", `Remove the stored provider "${p.id}"? Providers set through environment variables stay.`, "Remove"))) return; try { await db.ai.removeProvider(p.id); toast(`Removed ${p.id}`); loadProviders(); } catch (e) { toast(describeError(e), "bad"); } }, { size: "small", kind: "danger" }) : el("span", { class: "muted", title: "Configured through environment variables; edit saves an override to the config file" }, "env")) : null)))
        : notice(admin ? "No language model is configured. Add one below: a DeepSeek, OpenAI, Groq or other OpenAI-compatible key, or Anthropic via `ant auth login` on the server." : "No language model is configured; an administrator can add one here.", "warn");
      const anth = info ? el("div", { class: "row" }, el("span", { class: "muted", style: "min-width:12rem" }, "Anthropic sign-in on the server"), info.anthropicSignedIn ? chip("signed in (ant auth login or API key)", "ok") : chip("not signed in", "warn"), info.anthropicSignedIn ? null : el("span", { class: "muted" }, "On the server run ", el("code", {}, "ant auth login"), " (or set ANTHROPIC_API_KEY) and restart, or add an Anthropic key below.")) : null;
      setStatus(provBox, el("div", { class: "stack" }, list, el("div", { class: "stack tight" }, row("Default for Ask", ai.askProvider && ai.askProvider !== "none" ? ai.askProvider : null), row("Embeddings", ai.embedProvider), row("Embedding dimensions", ai.dims), anth), info ? el("p", { class: "muted" }, `Providers you add here are saved to ${info.configPath} on the server (owner-only permissions) and applied immediately; environment variables (ANTHROPIC_API_KEY, DEEPSEEK_API_KEY, OPENAI_API_KEY, GROQ_API_KEY, OPENROUTER_API_KEY, MISTRAL_API_KEY, GEMINI_API_KEY, OLLAMA_MODEL, MMDB_ASK_URL) configure them without the console.`) : el("p", { class: "muted" }, "Embeddings: VOYAGE_API_KEY, or MMDB_EMBED_URL + MMDB_EMBED_API_KEY for hosted embeddings; without them the built-in local embedder is used."), el("p", { class: "muted" }, authHint),
        admin && info ? el("div", { class: "row" }, btn("Add provider", () => openProvider(info), { kind: "primary", icon: "plus" })) : admin && !info ? notice("This server has no /v1/ai/providers endpoint (started with --no-ai or an older build): configure providers with environment variables.", "warn") : null));
    } catch (e) { setStatus(provBox, errorBox(e)); }
  };
  const openProvider = (info, existing) => {
    const presets = info.presets || [];
    const preset = el("select", { id: "pv-preset", "aria-label": "Preset" }, el("option", { value: "" }, "Choose a vendor preset"), presets.map((p) => el("option", { value: p.id }, p.id)));
    const id = el("input", { id: "pv-id", value: existing ? existing.id : "", placeholder: "deepseek", pattern: "[A-Za-z0-9_-]{1,40}", disabled: !!existing, autocomplete: "off" });
    const kind = el("select", { id: "pv-kind" }, el("option", { value: "openai" }, "OpenAI-compatible chat API"), el("option", { value: "anthropic" }, "Anthropic (official SDK)"));
    const url = el("input", { id: "pv-url", value: existing && existing.url ? existing.url.replace(/\/chat\/completions$/, "") : "", placeholder: "https://api.deepseek.com/v1", autocomplete: "off" });
    const model = el("input", { id: "pv-model", value: existing ? existing.model || "" : "", placeholder: "deepseek-chat", autocomplete: "off" });
    const key = el("input", { id: "pv-key", type: "password", autocomplete: "new-password", placeholder: existing ? "leave empty to keep the stored key" : "sk-... (or env:VAR_NAME)" });
    const keyHint = el("span", { class: "field-hint" }, "Stored on the server only; never shown again. Use env:NAME to read it from the server's environment.");
    const makeDefault = el("input", { type: "checkbox", id: "pv-default", checked: existing ? !!existing.default : !(info.active || []).length });
    const test = el("input", { type: "checkbox", id: "pv-test", checked: true });
    const err = el("div"); const result = el("div");
    if (existing) kind.value = existing.kind;
    const syncKind = () => { url.disabled = kind.value === "anthropic"; url.placeholder = kind.value === "anthropic" ? "SDK default (api.anthropic.com)" : "https://api.deepseek.com/v1"; key.placeholder = kind.value === "anthropic" && !existing ? "optional when the server is signed in with ant auth login" : key.placeholder; };
    kind.addEventListener("change", syncKind); syncKind();
    preset.addEventListener("change", () => { const p = presets.find((x) => x.id === preset.value); if (!p) return; if (!existing) id.value = p.id; kind.value = p.kind; url.value = p.url || ""; model.value = p.model || ""; syncKind(); setStatus(keyHint, el("span", {}, p.keyEnv ? `Key: paste it here, or set ${p.keyEnv} on the server and restart.` : p.id === "ollama" ? "Ollama needs no key; make sure the server can reach it." : "Any endpoint that speaks /chat/completions with tools.")); });
    const save = async (andTest) => {
      setStatus(err, null); setStatus(result, loading(andTest ? "Saving and testing (the model answers one short prompt)" : "Saving"));
      try {
        const pid = (existing ? existing.id : id.value.trim());
        if (!/^[A-Za-z0-9_-]{1,40}$/.test(pid)) throw new Error("Provider id: 1-40 letters, digits, - or _");
        const body = { kind: kind.value, default: makeDefault.checked, test: andTest };
        if (kind.value === "openai") { if (!url.value.trim()) throw new Error("URL is required for an OpenAI-compatible provider"); body.url = url.value.trim(); if (!model.value.trim()) throw new Error("Model is required"); }
        if (model.value.trim()) body.model = model.value.trim();
        if (key.value.trim()) body.apiKey = key.value.trim();
        const r = await db.ai.setProvider(pid, body);
        key.value = "";
        const t = r.test;
        setStatus(result, el("div", { class: "stack tight" }, el("div", { class: "row tight" }, chip("saved", "ok"), r.summary && r.summary.askError ? chip("warning", "warn") : null), t ? (t.ok ? el("div", { class: "row tight" }, statusDot("ok", `test passed with ${t.model || pid}`), el("span", { class: "muted" }, short(t.answer || "", 120))) : el("div", { class: "notice bad" }, icon("alert"), el("span", {}, `test failed: ${t.error || "unknown error"}`))) : null, r.summary && r.summary.askError ? el("span", { class: "muted" }, r.summary.askError) : null));
        toast(t && !t.ok ? `Saved ${pid}, but the test failed` : `Saved ${pid}`, t && !t.ok ? "bad" : "ok");
        loadProviders();
      } catch (e) { setStatus(result, null); setStatus(err, errorBox(e)); }
    };
    openModal(existing ? `Edit provider ${existing.id}` : "Add a language-model provider", el("div", { class: "stack" },
      existing ? null : field("Preset", preset, "Fills the kind, URL and model for a known vendor"),
      el("div", { class: "grid-2" }, field("Id (used as `provider` in requests)", id), field("Kind", kind)),
      field("API base URL", url, "for OpenAI-compatible APIs, e.g. https://api.deepseek.com/v1, https://api.openai.com/v1, http://127.0.0.1:11434/v1"),
      field("Model", model),
      el("label", { class: "field" }, el("span", { class: "field-label" }, "API key"), key, keyHint),
      el("div", { class: "row" }, toggle("Make this the default provider", makeDefault), toggle("Test after saving", test)),
      err, result), [btn("Cancel", closeModal), btn("Save", () => save(test.checked), { kind: "primary" })], { wide: true });
  };
  root.appendChild(el("div", { class: "grid-2" }, card("Connect", el("div", { class: "stack" }, el("div", { class: "row" }, el("span", { class: "muted" }, "MCP endpoint"), el("code", {}, url), btn("Copy", () => copyText(url), { size: "small", icon: "copy" })), ...snippetCards)), el("div", { class: "stack" }, card("Language-model providers for Ask", provBox, [btn("Refresh", loadProviders, { size: "small", icon: "refresh" })]), card("Why MCP", el("div", { class: "stack tight" }, el("p", {}, "An agent connected over MCP gets typed tools instead of raw SQL or HTTP: it can discover the schema from inferred shapes, run bounded queries, search by meaning, and keep memories across sessions in this database."), el("p", { class: "muted" }, "Tools respect the connecting user's role: a reader sees only read tools; mutating tools need writer or admin."))))));
  root.appendChild(card("Tools exposed by this server", toolsBox, [btn("Refresh", loadTools, { size: "small", icon: "refresh" })]));
  loadTools(); loadProviders();
};
