// Data views: dashboard, collections, documents, query, indexes, history.

import { views, call, db, el, btn, chip, card, field, toggle, table, docTable, kpi, pre, jsonView, jsonEditor, jsonDialog, confirmDialog, infoDialog, openModal, closeModal, errorBox, notice, loading, skeleton, empty, setStatus, toast, copyText, parseJson, fmtJson, short, formatBytes, formatNumber, timeAgo, listCollections, collectionSelect, dbState, refreshDatabases, selectDatabase, navigate, isAdmin, server, prefs, icon, describeError } from "./core.js";

// ------------------------------------------------------------ dashboard

views.home = (root) => {
  const head = el("div", { class: "page-head" }, el("div", {}, el("h1", {}, "Dashboard"), el("p", { class: "lede" }, "What this server holds, how it is doing, and what changed last.")), el("div", { class: "row" }, btn("New collection", () => navigate("collections"), { icon: "plus", kind: "primary" }), btn("Open query editor", () => navigate("query"), { icon: "terminal" })));
  const tiles = el("div", { class: "kpis" }, skeleton(1));
  const dbCard = el("div", {}, skeleton(3));
  const collCard = el("div", {}, skeleton(4));
  const changesCard = el("div", {}, skeleton(4));
  const engineCard = el("div", {}, skeleton(3));
  root.append(head, tiles, el("div", { class: "grid-2" }, card("Databases", dbCard), card(`Collections in ${dbState.current}`, collCard)), el("div", { class: "grid-2" }, card("Recent changes", changesCard), card("Engine", engineCard)));
  (async () => {
    try {
      const [dbs, cols, stats] = await Promise.all([refreshDatabases(), listCollections(), call({ stats: true })]);
      const counts = await Promise.all(cols.map((c) => call({ count: c.short }).then((r) => r.count).catch(() => null)));
      const docs = counts.reduce((a, b) => a + (b || 0), 0);
      setStatus(tiles, el("div", { class: "kpis" }, kpi(dbs.length, "databases"), kpi(cols.length, `collections in ${dbState.current}`), kpi(docs, "documents"), kpi(stats.indexes ?? 0, "indexes"), kpi(formatBytes((stats.segment_bytes || 0) + (stats.memtable_bytes || 0)), "stored"), kpi(stats.livePipelines ?? 0, "live pipelines")));
      tiles.replaceWith(tiles.firstChild);
      setStatus(dbCard, table(["Database", { label: "Collections", num: true }, { label: "Documents", num: true }, ""], dbs.map((d) => [el("a", { href: "#collections", onclick: () => selectDatabase(d.name) }, d.name), formatNumber(d.collections ?? "?"), formatNumber(d.documents ?? "?"), d.name === dbState.current ? chip("current", "ok") : btn("Switch", () => { selectDatabase(d.name); navigate("collections"); }, { size: "small" })]), { emptyText: "No databases" }));
      setStatus(collCard, cols.length ? table(["Collection", "Kind", { label: "Documents", num: true }], cols.map((c, i) => [el("a", { href: "#documents", onclick: () => localStorage.setItem("mmdb-ui-coll", c.short) }, c.short), kindChip(c), formatNumber(counts[i] ?? "?")])) : empty("No collections in this database yet", btn("Create one", () => navigate("collections"), { kind: "primary", size: "small" })));
      setStatus(engineCard, el("div", { class: "stack" }, el("div", { class: "kv-grid" },
        kv("Version", stats.version), kv("Actor", el("code", {}, String(stats.actor || "").slice(0, 16))), kv("Segments", `${(stats.segments_l0 || 0) + (stats.segments_l1 || 0)} (${formatBytes(stats.segment_bytes || 0)})`), kv("Memtable", formatBytes(stats.memtable_bytes || 0)), kv("Writes since start", formatNumber(stats.writes ?? 0)), kv("Cache hit ratio", ratio(stats.cache_hits, stats.cache_misses)), kv("Open snapshots", formatNumber(stats.open_snapshots ?? 0)), kv("Compactions", formatNumber(stats.compactions ?? 0))),
        el("div", { class: "row" }, btn("Metrics", () => navigate("cluster"), { size: "small", icon: "chart" }), btn("Replication", () => navigate("replication"), { size: "small", icon: "cluster" }), btn("Run maintenance", async () => { try { const r = await call({ maintenance: true }); toast(`Maintenance: ${Object.entries(r).map(([k, v]) => `${k} ${v}`).join(", ")}`); } catch (e) { toast(describeError(e), "bad"); } }, { size: "small" }))));
    } catch (e) { setStatus(collCard, errorBox(e)); setStatus(dbCard, errorBox(e)); setStatus(engineCard, errorBox(e)); }
    try {
      const r = await call({ changes: true, since: 0, limit: 2000 });
      const last = (r.changes || []).filter((c) => !/(^|\.)_ui_/.test(String(c.collection)) && (prefs.showSystem || !String(c.collection).startsWith("_system."))).slice(-12).reverse();
      setStatus(changesCard, last.length ? table(["Op", "Collection", "Id", "When"], last.map((c) => [opChip(c.op), el("code", {}, c.collection), el("span", { class: "mono" }, short(c.id, 40)), timeAgo(c.time && c.time.$date)])) : empty("No changes recorded yet"));
    } catch (e) { setStatus(changesCard, errorBox(e)); }
  })();
};
const kv = (k, v) => el("div", { class: "kv" }, el("span", { class: "kv-k" }, k), el("span", { class: "kv-v" }, v));
const ratio = (h = 0, m = 0) => (h + m ? `${Math.round((100 * h) / (h + m))}%` : "n/a");
export const opChip = (op) => chip(op, op === "delete" ? "bad" : op === "insert" ? "ok" : "warn");
export const kindChip = (c) => (c.key === "bytes" ? chip("key-value") : c.timeseries ? chip("time series", "info") : c.mergeable ? chip("mergeable", "ok") : chip("documents"));

// ------------------------------------------------------------ collections

views.collections = (root) => {
  root.appendChild(el("div", { class: "page-head" }, el("div", {}, el("h1", {}, "Collections"), el("p", { class: "lede" }, el("span", {}, "Database "), el("code", { "data-db-name": "" }, dbState.current), el("span", {}, ". Create collections with validation, history windows, TTL, mergeable (CRDT) mode or time-series options; inspect inferred shapes; drop them."))), el("div", { class: "row" }, btn("New collection", () => openCreate(), { icon: "plus", kind: "primary" }), btn("Refresh", () => refresh(), { icon: "refresh" }))));
  const list = el("div", {}, skeleton(4));
  const search = el("input", { type: "search", placeholder: "Filter collections", "aria-label": "Filter collections", id: "coll-filter" });
  let cache = [];
  const render = () => {
    const q = search.value.trim().toLowerCase();
    const rows = cache.filter((c) => !q || c.short.includes(q));
    if (!cache.length) { setStatus(list, empty("No collections in this database. Create one, or insert a document to auto-create it.", btn("Create collection", () => openCreate(), { kind: "primary", size: "small" }))); return; }
    setStatus(list, table(["Name", { label: "Documents", num: true }, "Kind", "History", "Options", ""], rows.map((c) => [
      el("a", { href: "#documents", class: "strong", onclick: () => localStorage.setItem("mmdb-ui-coll", c.short) }, c.short),
      formatNumber(c.count ?? "?"),
      kindChip(c),
      el("span", { class: "mono" }, c.history_ns ? humanNs(c.history_ns) : "off"),
      el("span", { class: "row tight" }, c.validation ? chip("schema", "warn") : null, c.ttl ? chip(`ttl ${c.ttl.path}`, "warn") : null, c.timeseries ? chip(`${c.timeseries.time_field || c.timeseries.timeField} / ${c.timeseries.granularity}`) : null, c.embed ? chip(`embed ${(c.embed.paths || []).join(",")} → ${c.embed.into || "embedding"}`, "ok") : null),
      el("div", { class: "row tight" },
        btn("Browse", () => { localStorage.setItem("mmdb-ui-coll", c.short); navigate("documents"); }, { size: "small" }),
        btn("Shapes", () => showShapes(c.short), { size: "small" }),
        btn("Meta", () => infoDialog(`${c.short} metadata`, jsonView(c)), { size: "small" }),
        btn("Drop", async () => { if (!(await confirmDialog("Drop collection", `Drop "${c.short}" and its ${formatNumber(c.count ?? "?")} documents? This cannot be undone.`, "Drop"))) return; try { await call({ dropCollection: c.short }); toast(`Dropped ${c.short}`); refresh(); } catch (e) { toast(describeError(e), "bad"); } }, { size: "small", kind: "danger" })),
    ]), { emptyText: "No collection matches the filter" }));
  };
  const refresh = async () => {
    setStatus(list, skeleton(4));
    try {
      cache = await listCollections();
      render();
      const counts = await Promise.all(cache.map((c) => call({ count: c.short }).then((r) => r.count).catch(() => null)));
      cache.forEach((c, i) => { c.count = counts[i]; });
      render();
    } catch (e) { setStatus(list, errorBox(e)); }
  };
  search.addEventListener("input", render);
  const showShapes = async (name) => {
    try {
      const s = await call({ shapes: name });
      const paths = Object.entries(s.paths || {}).map(([p, types]) => [el("code", {}, p), el("span", { class: "row tight" }, Object.entries(types).map(([t, n]) => chip(`${t} ${formatNumber(n)}`)))]);
      infoDialog(`Shapes of ${name}`, el("div", { class: "stack" }, el("div", { class: "kpis" }, kpi(s.documents, "documents"), kpi((s.shapes || []).length, "distinct shapes"), kpi(paths.length, "paths")), paths.length ? table(["Path", "Types seen"], paths) : empty("No documents yet")));
    } catch (e) { toast(describeError(e), "bad"); }
  };
  const openCreate = () => {
    const name = el("input", { id: "cc-name", placeholder: "orders", autocomplete: "off" });
    const key = el("select", { id: "cc-key" }, el("option", { value: "id" }, "documents (_id)"), el("option", { value: "bytes" }, "key-value (byte keys)"));
    const history = el("input", { id: "cc-history", value: "7d", placeholder: "7d, 0 to disable" });
    const mergeable = el("input", { type: "checkbox", id: "cc-mergeable" });
    const ttlPath = el("input", { id: "cc-ttl-path", placeholder: "createdAt" }); const ttlAfter = el("input", { id: "cc-ttl-after", placeholder: "30d" });
    const tsOn = el("input", { type: "checkbox", id: "cc-ts" });
    const tsField = el("input", { id: "cc-ts-field", value: "ts" }); const tsMeta = el("input", { id: "cc-ts-meta", placeholder: "sensor (optional)" });
    const tsGran = el("select", { id: "cc-ts-gran" }, ["seconds", "minutes", "hours"].map((g) => el("option", { value: g }, g))); const tsRet = el("input", { id: "cc-ts-ret", placeholder: "90d (optional)" });
    const schema = jsonEditor({ id: "cc-schema", rows: 5, placeholder: '{"type":"object","required":["name"],"properties":{"name":{"type":"string"}}}' });
    const emPaths = el("input", { id: "cc-embed-paths", placeholder: "title, body" }); const emInto = el("input", { id: "cc-embed-into", value: "embedding" });
    const emProv = el("select", { id: "cc-embed-provider" }, ["default", "local", "voyage", "openai"].map((v) => el("option", { value: v }, v)));
    const err = el("div");
    const body = el("div", { class: "stack" },
      el("div", { class: "grid-2" }, field("Name", name), field("Key mode", key), field("History window", history, "time travel retention"), toggle("Mergeable: documents are CRDTs and sync offline", mergeable)),
      el("details", {}, el("summary", {}, "Expiry (TTL)"), el("div", { class: "grid-2" }, field("Timestamp path", ttlPath), field("Expire after", ttlAfter))),
      el("details", {}, el("summary", {}, "Time series"), el("div", { class: "grid-2" }, toggle("Time-series collection", tsOn), field("Time field", tsField), field("Meta field", tsMeta), field("Granularity", tsGran), field("Retention", tsRet))),
      el("details", {}, el("summary", {}, "Auto-embeddings (AI)"), el("div", { class: "stack" }, el("p", { class: "muted" }, "Text at these paths is embedded by the server's embedding provider after every insert or update and written into the vector field; a vector index on it is created automatically."), el("div", { class: "grid-3" }, field("Text paths", emPaths, "comma separated"), field("Vector field", emInto), field("Provider", emProv)))),
      el("details", {}, el("summary", {}, "Validation (JSON Schema)"), schema.el), err);
    openModal("Create collection", body, [btn("Cancel", closeModal), btn("Create", async () => {
      try {
        const options = { key: key.value };
        if (history.value.trim()) options.history = /^\d+$/.test(history.value.trim()) ? Number(history.value) : history.value.trim();
        if (mergeable.checked) options.mergeable = true;
        if (ttlPath.value.trim()) options.ttl = { path: ttlPath.value.trim(), after: ttlAfter.value.trim() || "30d" };
        if (tsOn.checked) { options.timeseries = { timeField: tsField.value.trim() || "ts", granularity: tsGran.value }; if (tsMeta.value.trim()) options.timeseries.metaField = tsMeta.value.trim(); if (tsRet.value.trim()) options.timeseries.retention = tsRet.value.trim(); }
        const v = schema.parse("Validation schema"); if (v) options.validation = v;
        if (emPaths.value.trim()) { options.embed = { paths: emPaths.value.split(",").map((x) => x.trim()).filter(Boolean), into: emInto.value.trim() || "embedding" }; if (emProv.value !== "default") options.embed.provider = emProv.value; }
        await call({ createCollection: name.value.trim(), options });
        toast(`Created ${name.value.trim()}`); closeModal(); refresh();
      } catch (e) { setStatus(err, errorBox(e)); }
    }, { kind: "primary" })], { wide: true });
  };
  root.appendChild(card(el("div", { class: "row" }, el("h2", {}, "All collections"), search), list));
  refresh();
  root.addEventListener("db-changed", refresh);
};
function humanNs(ns) { const h = ns / 3.6e12; return h >= 48 ? `${Math.round(h / 24)} d` : `${Math.round(h)} h`; }

// ------------------------------------------------------------ documents

views.documents = (root) => {
  root.appendChild(el("div", { class: "page-head" }, el("div", {}, el("h1", {}, "Documents"), el("p", { class: "lede" }, "Filter, sort, project and page through a collection. Point the time-travel picker at any instant inside the history window to read the past. Insert, replace, patch with update operators, delete, and inspect the query plan."))));
  let coll = "";
  const filter = jsonEditor({ id: "d-filter", value: "{}", rows: 3, onRun: () => run() });
  const sort = el("input", { id: "d-sort", placeholder: '{"_id": 1}' });
  const project = el("input", { id: "d-project", placeholder: '{"name": 1}' });
  const limit = el("input", { id: "d-limit", type: "number", value: "25", min: "1" });
  const skip = el("input", { id: "d-skip", type: "number", value: "0", min: "0" });
  const asOf = el("input", { id: "d-asof", type: "datetime-local", step: "1" });
  const result = el("div"); const meta = el("div", { class: "muted" });
  const run = async () => {
    if (!coll) { setStatus(result, empty("Choose a collection")); return; }
    setStatus(result, skeleton(5));
    try {
      const req = { find: coll, filter: filter.parse("Filter") || {}, limit: Number(limit.value) || 25, skip: Number(skip.value) || 0 };
      const s = parseJson(sort.value, "Sort"); if (s) req.sort = s;
      const p = parseJson(project.value, "Projection"); if (p) req.project = p;
      if (asOf.value) req.asOf = new Date(asOf.value).toISOString();
      const t0 = performance.now();
      const r = await call(req);
      meta.textContent = `${r.docs.length} document(s) in ${(performance.now() - t0).toFixed(1)} ms${req.asOf ? ` as of ${req.asOf}` : ""}`;
      setStatus(result, docTable(r.docs, { actions: (d) => [
        btn("Edit", () => jsonDialog(`Replace ${JSON.stringify(d._id)}`, d, "Replace", async (doc) => { await call({ replace: coll, id: d._id, doc }); toast("Replaced"); run(); }), { size: "small", icon: "edit" }),
        btn("Patch", () => jsonDialog(`Patch ${JSON.stringify(d._id)} with update operators`, { $set: {}, $inc: {} }, "Apply", async (patch) => { const r2 = await call({ updateOne: coll, filter: { _id: d._id }, patch }); toast(`matched ${r2.matched}, modified ${r2.modified}`); run(); }), { size: "small" }),
        btn("History", () => { localStorage.setItem("mmdb-ui-coll", coll); localStorage.setItem("mmdb-ui-hist-id", JSON.stringify(d._id)); navigate("history"); }, { size: "small", icon: "history" }),
        btn("Delete", async () => { if (await confirmDialog("Delete document", `Delete ${JSON.stringify(d._id)} from ${coll}?`, "Delete")) { try { await call({ deleteOne: coll, filter: { _id: d._id } }); toast("Deleted"); run(); } catch (e) { toast(describeError(e), "bad"); } } }, { size: "small", kind: "danger", icon: "trash" }),
      ] }));
    } catch (e) { setStatus(result, errorBox(e)); }
  };
  const explain = async () => { try { const r = await call({ explain: true, find: coll, filter: filter.parse("Filter") || {} }); infoDialog("Query plan", jsonView(r)); } catch (e) { toast(describeError(e), "bad"); } };
  const sel = collectionSelect("d-coll", "mmdb-ui-coll", (v) => { coll = v; skip.value = "0"; run(); });
  root.appendChild(card(null, el("div", { class: "stack" },
    el("div", { class: "grid-4" }, field("Collection", sel), field("Sort", sort), field("Projection", project), field("Read as of (time travel)", asOf)),
    el("div", { class: "grid-4" }, el("div", { class: "span-2" }, field("Filter", filter.el)), field("Limit", limit), field("Skip", skip)),
    el("div", { class: "row" }, btn("Run", run, { kind: "primary", icon: "play" }), btn("Explain", explain), btn("Insert", () => jsonDialog(`Insert into ${coll}`, { name: "example", tags: ["a"] }, "Insert", async (doc) => { const r = await call({ insert: coll, docs: Array.isArray(doc) ? doc : [doc] }); toast(`Inserted ${r.inserted}`); run(); }), { icon: "plus" }), el("span", { class: "spacer" }), btn("Previous", () => { skip.value = String(Math.max(0, Number(skip.value) - Number(limit.value))); run(); }), btn("Next", () => { skip.value = String(Number(skip.value) + Number(limit.value)); run(); }), meta))));
  root.appendChild(result);
  root.addEventListener("db-changed", () => sel.reload());
};

// ------------------------------------------------------------ query

const TEMPLATES = {
  find: { find: "users", filter: { age: { $gte: 18 } }, sort: { name: 1 }, limit: 20 },
  aggregate: { aggregate: "orders", pipeline: [{ $match: { status: "paid" } }, { $group: { _id: "$customer", total: { $sum: "$amount" }, n: { $count: {} } } }, { $sort: { total: -1 } }, { $limit: 10 }] },
  count: { count: "users", filter: {} },
  update: { update: "users", filter: { _id: "u1" }, patch: { $set: { role: "admin" }, $inc: { visits: 1 } }, upsert: true },
  insert: { insert: "users", docs: [{ _id: "u1", name: "Ada", tags: ["math"] }] },
  "time travel": { find: "users", filter: {}, asOf: new Date(Date.now() - 3600e3).toISOString() },
  transaction: { transaction: [{ update: "acct", filter: { _id: "a" }, patch: { $inc: { bal: -10 } } }, { update: "acct", filter: { _id: "b" }, patch: { $inc: { bal: 10 } } }] },
  "hybrid search": { aggregate: "products", pipeline: [{ $search: { text: { path: ["title", "description"], query: "trail running shoe", weight: 1 }, vector: { path: "embedding", query: [0.1, 0.2, 0.3], k: 50, weight: 1.5 }, filter: { "stock.qty": { $gt: 0 } }, fusion: "rrf", limit: 20 } }] },
  "graph traverse": { aggregate: "people", pipeline: [{ $match: { _id: "a" } }, { $traverse: { via: "friends", direction: "out", depth: [1, 2], as: "network" } }, { $project: { ids: "$network._id" } }] },
  "time buckets": { aggregate: "metrics", pipeline: [{ $match: { ts: { $within: "24h" } } }, { $window: { $timeBucket: { path: "ts", size: "1h", partitionBy: "$sensor", output: { avg: { $avg: "$value" }, n: { $count: {} } }, fill: "linear" } } }] },
  "list databases": { listDatabases: true },
};
const STAGES = {
  $match: { $match: { field: { $gte: 1 } } }, $project: { $project: { name: 1, total: { $multiply: ["$price", "$qty"] } } }, $addFields: { $addFields: { year: { $year: "$ts" } } }, $unset: { $unset: ["secret"] },
  $unwind: { $unwind: { path: "$items", preserveNullAndEmptyArrays: false } }, $group: { $group: { _id: "$cust", total: { $sum: "$amount" }, n: { $count: {} }, avg: { $avg: "$amount" } } },
  $sort: { $sort: { total: -1 } }, $limit: { $limit: 10 }, $skip: { $skip: 0 }, $count: { $count: "n" }, $sample: { $sample: { size: 5 } },
  $lookup: { $lookup: { from: "customers", localField: "cust", foreignField: "_id", as: "customer" } },
  $traverse: { $traverse: { via: "friends", direction: "out", depth: [1, 2], as: "network", unique: "node" } },
  $graphLookup: { $graphLookup: { from: "people", startWith: "$friends", connectFromField: "friends", connectToField: "_id", as: "reach", maxDepth: 2 } },
  $search: { $search: { text: { path: ["title"], query: "running shoes", weight: 1 }, vector: { path: "embedding", query: [0.1, 0.2], k: 50, weight: 1.5 }, geo: { path: "loc", near: [77.59, 12.97], decay: "10km" }, recency: { path: "listedAt", halfLife: "30d" }, fusion: "rrf", limit: 20 } },
  $knn: { $knn: { path: "embedding", query: [0.1, 0.2, 0.3], k: 10, filter: {} } }, $geoNear: { $geoNear: { near: [77.59, 12.97], distanceField: "dist", maxDistance: 5000 } },
  "$window.$timeBucket": { $window: { $timeBucket: { path: "ts", size: "1h", partitionBy: "$sensor", output: { avg: { $avg: "$value" }, rate: { $rate: "$counter" } }, fill: "linear" } } },
  $downsample: { $downsample: { path: "ts", size: "15m", of: "$value", keep: ["avg", "min", "max", "count"], partitionBy: "$sensor" } },
  "$window.$locf": { $window: { $locf: { path: "value", partitionBy: "$sensor", sortBy: "ts" } } },
  $bucket: { $bucket: { groupBy: "$price", boundaries: [0, 10, 100, 1000], default: "other", output: { n: { $count: {} } } } },
  $sortByCount: { $sortByCount: "$tag" }, $facet: { $facet: { byStatus: [{ $sortByCount: "$status" }], top: [{ $sort: { amount: -1 } }, { $limit: 3 }] } },
  $validate: { $validate: { schema: { type: "object", required: ["name"] } } }, $graphStats: { $graphStats: { via: "friends", as: "degree" } },
  $fn: { $fn: { name: "echo", input: { doubled: { $multiply: ["$v", 2] } }, as: "out" } }, $out: { $out: "snapshot_collection" }, $merge: { $merge: { into: "summary", on: "_id", whenMatched: "merge", whenNotMatched: "insert" } },
  $replaceRoot: { $replaceRoot: { newRoot: "$customer" } }, $documents: { $documents: [{ a: 1 }, { a: 2 }] },
};
const HISTORY_KEY = "mmdb-ui-query-history";

views.query = (root) => {
  root.appendChild(el("div", { class: "page-head" }, el("div", {}, el("h1", {}, "Query"), el("p", { class: "lede" }, "Send any request document to the current database. Templates cover the common operations; the stage picker inserts snippets for every pipeline stage, including hybrid search, graph traversal, vector k-NN, time buckets and WASM functions. Ctrl+Enter runs."))));
  // A request handed over from another view (for example a query the Ask model ran) opens here once.
  const draft = localStorage.getItem("mmdb-ui-query-draft"); if (draft) localStorage.removeItem("mmdb-ui-query-draft");
  const editor = jsonEditor({ id: "q-editor", value: draft || TEMPLATES.find, rows: 14, onRun: () => run() });
  const tsel = el("select", { id: "q-template", "aria-label": "Template" }, el("option", { value: "" }, "Templates"), Object.keys(TEMPLATES).map((k) => el("option", { value: k }, k)));
  tsel.addEventListener("change", () => { if (tsel.value) editor.value = TEMPLATES[tsel.value]; tsel.value = ""; });
  const ssel = el("select", { id: "q-stage", "aria-label": "Insert pipeline stage" }, el("option", { value: "" }, "Insert stage"), Object.keys(STAGES).map((k) => el("option", { value: k }, k)));
  ssel.addEventListener("change", () => {
    if (!ssel.value) return;
    try {
      const req = editor.parse("Request") || {};
      if (!Array.isArray(req.pipeline)) { req.aggregate = req.aggregate || req.find || req.count || "collection"; delete req.find; delete req.count; req.pipeline = req.filter ? [{ $match: req.filter }] : []; delete req.filter; delete req.sort; delete req.limit; }
      req.pipeline.push(STAGES[ssel.value]);
      editor.value = req;
    } catch (e) { toast(describeError(e), "bad"); }
    ssel.value = "";
  });
  const out = el("div"); const meta = el("div", { class: "muted" });
  let lastResult = null; let mode = "table";
  const render = () => {
    if (lastResult === null) return;
    const docs = lastResult.docs || lastResult.results || lastResult.changes || lastResult.versions || lastResult.items || lastResult.collections || lastResult.databases || lastResult.indexes || lastResult.functions;
    if (mode === "table" && Array.isArray(docs) && docs.length && docs.every((d) => d && typeof d === "object" && !Array.isArray(d))) setStatus(out, docTable(docs));
    else setStatus(out, jsonView(lastResult));
  };
  const history = (() => { try { return JSON.parse(localStorage.getItem(HISTORY_KEY) || "[]"); } catch { return []; } })();
  const histBox = el("div");
  const renderHist = () => setStatus(histBox, history.length ? el("div", { class: "hist" }, history.slice(0, 12).map((h) => el("button", { type: "button", class: "hist-item", onclick: () => { editor.value = h.req; } }, el("span", { class: "mono" }, short(h.req, 90)), el("span", { class: "muted" }, `${h.ms} ms`)))) : el("span", { class: "muted" }, "Queries you run appear here."));
  const run = async () => {
    setStatus(out, loading("Running"));
    try {
      const req = editor.parse("Request");
      const t0 = performance.now();
      lastResult = await call(req);
      const ms = (performance.now() - t0).toFixed(1);
      meta.textContent = `${ms} ms`;
      history.unshift({ req, ms }); history.splice(30); localStorage.setItem(HISTORY_KEY, JSON.stringify(history)); renderHist();
      render();
    } catch (e) { setStatus(out, errorBox(e)); }
  };
  const seg = el("div", { class: "seg", role: "group" },
    el("button", { type: "button", "aria-pressed": "true", onclick: (e) => { mode = "table"; seg.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", b === e.currentTarget)); render(); } }, "Table"),
    el("button", { type: "button", "aria-pressed": "false", onclick: (e) => { mode = "json"; seg.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", b === e.currentTarget)); render(); } }, "JSON"));
  root.appendChild(el("div", { class: "grid-side" },
    el("div", { class: "stack" }, card(null, el("div", { class: "stack" }, el("div", { class: "row" }, tsel, ssel, el("span", { class: "spacer" }), btn("Format", () => editor.format())), editor.el,
      el("div", { class: "row" }, btn("Run", run, { kind: "primary", icon: "play", title: "Ctrl+Enter" }), seg, btn("Copy result", () => copyText(lastResult ? fmtJson(lastResult) : editor.value), { icon: "copy" }), meta))), out),
    card("Recent queries", histBox)));
  renderHist();
};

// ------------------------------------------------------------ indexes

views.indexes = (root) => {
  root.appendChild(el("div", { class: "page-head" }, el("div", {}, el("h1", {}, "Indexes"), el("p", { class: "lede" }, "Path indexes (compound, unique, sparse) give exact lookups and feed the planner. Text indexes rank with BM25, vector indexes answer k-NN through HNSW, geo indexes cover geohash cells."))));
  let coll = "";
  const list = el("div");
  const refresh = async () => {
    if (!coll) { setStatus(list, empty("Choose a collection")); return; }
    setStatus(list, skeleton(3));
    try {
      const r = await call({ listIndexes: coll });
      const ixs = r.indexes || [];
      setStatus(list, table(["Name", "Kind", "Paths", "Options", ""], ixs.map((ix) => [el("code", {}, ix.name), chip(ix.kind, "info"), el("code", {}, (ix.paths || [ix.path]).join(", ")), el("span", { class: "row tight" }, ix.unique ? chip("unique", "warn") : null, ix.sparse ? chip("sparse") : null, ix.metric ? chip(ix.metric) : null, ix.dims ? chip(`${ix.dims} dims`) : null),
        btn("Drop", async () => { if (await confirmDialog("Drop index", `Drop index ${ix.name}?`, "Drop")) { try { await call({ dropIndex: coll, name: ix.name }); toast("Dropped"); refresh(); } catch (e) { toast(describeError(e), "bad"); } } }, { size: "small", kind: "danger" })]), { emptyText: "No indexes on this collection" }));
    } catch (e) { setStatus(list, errorBox(e)); }
  };
  const kind = el("select", { id: "ix-kind" }, ["path", "text", "vector", "geo"].map((k) => el("option", { value: k }, k)));
  const paths = el("input", { id: "ix-paths", placeholder: "user, score" });
  const name = el("input", { id: "ix-name", placeholder: "optional" });
  const unique = el("input", { type: "checkbox", id: "ix-unique" }); const sparse = el("input", { type: "checkbox", id: "ix-sparse" });
  const metric = el("select", { id: "ix-metric" }, ["cosine", "l2", "dot"].map((k) => el("option", { value: k }, k))); const dims = el("input", { id: "ix-dims", type: "number", placeholder: "optional" });
  const out = el("div");
  const create = async () => {
    try {
      const ps = paths.value.split(",").map((s) => s.trim()).filter(Boolean);
      if (!ps.length) throw new Error("Enter at least one path");
      const index = { kind: kind.value, paths: ps };
      if (name.value.trim()) index.name = name.value.trim();
      if (kind.value === "path") { index.unique = unique.checked; index.sparse = sparse.checked; }
      if (kind.value === "vector") { index.path = ps[0]; index.metric = metric.value; if (dims.value) index.dims = Number(dims.value); }
      if (kind.value === "geo") index.path = ps[0];
      const t0 = performance.now();
      const r = await call({ createIndex: coll, index });
      setStatus(out, el("div", { class: "row" }, chip(`built in ${(performance.now() - t0).toFixed(0)} ms`, "ok"), el("code", {}, r.index && r.index.name || "")));
      refresh();
    } catch (e) { setStatus(out, errorBox(e)); }
  };
  const sel = collectionSelect("ix-coll", "mmdb-ui-coll", (v) => { coll = v; refresh(); });
  root.appendChild(el("div", { class: "grid-side" },
    card(el("div", { class: "row" }, el("h2", {}, "Indexes on"), sel), list),
    card("Create an index", el("div", { class: "stack" }, field("Kind", kind), field("Paths (comma separated)", paths), field("Name", name), el("div", { class: "row" }, toggle("unique", unique), toggle("sparse", sparse)), field("Vector metric", metric), field("Vector dimensions", dims), btn("Create index", create, { kind: "primary", icon: "plus" }), out))));
  root.addEventListener("db-changed", () => sel.reload());
};

// ------------------------------------------------------------ history

views.history = (root) => {
  root.appendChild(el("div", { class: "page-head" }, el("div", {}, el("h1", {}, "History and time travel"), el("p", { class: "lede" }, "Every collection keeps versions for its history window. Read a document's version timeline and compare its state between two instants."))));
  let coll = "";
  const id = el("input", { id: "h-id", value: localStorage.getItem("mmdb-ui-hist-id") || "", placeholder: 'document id as JSON, e.g. "u1" or 42' });
  const from = el("input", { id: "h-from", type: "datetime-local", step: "1" }); const to = el("input", { id: "h-to", type: "datetime-local", step: "1" });
  const versions = el("div"); const diffOut = el("div");
  const parseId = () => { const t = id.value.trim(); try { return JSON.parse(t); } catch { return t; } };
  const loadHistory = async () => {
    setStatus(versions, skeleton(3));
    try {
      const r = await call({ history: coll, id: parseId(), limit: 100 });
      const vs = r.versions || [];
      if (!vs.length) { setStatus(versions, empty("No versions found for this id")); return; }
      setStatus(versions, el("ol", { class: "timeline" }, vs.map((v, i) => el("li", { class: "tl-item" }, el("div", { class: "tl-head" }, chip(i === 0 ? "current" : `version ${vs.length - i}`, i === 0 ? "ok" : "neutral"), el("span", { class: "mono" }, v.time && v.time.$date || String(v.time || v.ts)), v.doc ? null : chip("deleted", "bad")), v.doc ? jsonView(v.doc) : null))));
    } catch (e) { setStatus(versions, errorBox(e)); }
  };
  const diff = async () => {
    setStatus(diffOut, skeleton(2));
    try {
      const r = await call({ diff: coll, id: parseId(), from: from.value ? new Date(from.value).toISOString() : new Date(Date.now() - 86400e3).toISOString(), to: to.value ? new Date(to.value).toISOString() : "now" });
      const ch = r.changes || [];
      setStatus(diffOut, el("div", { class: "stack" }, ch.length ? table(["Path", "From", "To"], ch.map((c) => [el("code", {}, c.path), el("span", { class: "cell-json" }, short(c.from ?? null)), el("span", { class: "cell-json" }, short(c.to ?? null))])) : notice("No differences between the two instants"), el("details", {}, el("summary", {}, "Raw diff response"), jsonView(r))));
    } catch (e) { setStatus(diffOut, errorBox(e)); }
  };
  const sel = collectionSelect("h-coll", "mmdb-ui-coll", (v) => { coll = v; });
  root.appendChild(el("div", { class: "grid-side" },
    el("div", { class: "stack" }, card(null, el("div", { class: "stack" }, el("div", { class: "grid-2" }, field("Collection", sel), field("Document id", id)), el("div", { class: "row" }, btn("Load versions", loadHistory, { kind: "primary", icon: "history" })))), versions),
    card("Diff between two instants", el("div", { class: "stack" }, field("From (default: 24 h ago)", from), field("To (default: now)", to), btn("Diff", diff, { kind: "primary" }), diffOut))));
  root.addEventListener("db-changed", () => sel.reload());
};
