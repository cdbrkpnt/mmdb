// Cluster views: replication (Raft), sharding (router) and metrics.

import { views, call, db, el, btn, chip, card, field, toggle, table, kpi, jsonView, errorBox, notice, loading, skeleton, empty, setStatus, toast, copyText, formatBytes, formatNumber, isStatus, prefs, savePrefs, head, statusDot, getSession } from "./core.js";

const NODES_KEY = "mmdb-ui-cluster-nodes";
const ROUTER_KEY = "mmdb-ui-router-url";
const readList = (k) => { try { return JSON.parse(localStorage.getItem(k) || "[]"); } catch { return []; } };
const writeList = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* storage unavailable */ } };

/** GET a JSON endpoint on another mmdb node with this session's token. */
async function fetchNode(url, path) {
  const base = url.replace(/\/+$/, "");
  const token = getSession().token;
  let r;
  try { r = await fetch(`${base}${path}`, { headers: token ? { Authorization: `Bearer ${token}` } : {} }); }
  catch (e) { throw new Error(`could not reach ${base}: ${e.message}. Check the address, and that it allows cross-origin requests from this console.`); }
  if (!r.ok) { let msg = r.statusText; try { const j = await r.json(); msg = j?.error?.message || msg; } catch { /* non-JSON */ } const e = new Error(`${r.status} ${msg}`); e.status = r.status; throw e; }
  return r.json();
}

const roleKind = (role) => (role === "leader" ? "ok" : role === "follower" ? "neutral" : role === "candidate" ? "warn" : "bad");

// ------------------------------------------------------------ replication

views.replication = (root) => {
  const refreshBtn = btn("Refresh", () => load(), { icon: "refresh" });
  const auto = el("input", { type: "checkbox", id: "rp-auto" });
  root.appendChild(head("Replication", "Raft consensus replicates every commit to a majority of nodes. The leader accepts writes; followers serve reads and redirect writes with a 503 and the leader's address. Lag is how far a node's applied state trails the commit index.", [toggle("Auto-refresh (3 s)", auto), refreshBtn]));
  const banner = el("div");
  const summary = el("div", {}, skeleton(2));
  const nodesBox = el("div", {}, skeleton(3));
  const logBox = el("div", {}, skeleton(3));
  const othersBox = el("div");
  const raw = el("div");
  const others = readList(NODES_KEY);
  const otherInput = el("input", { id: "rp-node-url", placeholder: "http://127.0.0.1:7820", "aria-label": "Another node's HTTP URL" });

  const renderOthers = async (selfStatus) => {
    const rows = [];
    const selfRow = [el("span", { class: "strong" }, new URL(prefs.url).host, " ", chip("this console", "info")), selfStatus && selfStatus.raft ? chip(`node ${selfStatus.raft.node}`, "neutral") : el("span", { class: "muted" }, "-"), selfStatus && selfStatus.raft ? chip(selfStatus.raft.role, roleKind(selfStatus.raft.role)) : chip(selfStatus ? selfStatus.mode : "?", "neutral"), selfStatus && selfStatus.raft ? formatNumber(selfStatus.raft.commitIndex) : "-", selfStatus && selfStatus.raft ? formatNumber(selfStatus.raft.appliedIndex) : "-", selfStatus ? (selfStatus.readOnly ? chip("read-only", "warn") : chip("writable", "ok")) : "-", ""];
    rows.push(selfRow);
    const selfUrl = prefs.url.replace(/\/+$/, "");
    const results = await Promise.all(others.filter((u) => u.replace(/\/+$/, "") !== selfUrl).map((u) => fetchNode(u, "/v1/cluster/status").then((s) => ({ u, s })).catch((e) => ({ u, e }))));
    for (const r of results) {
      const act = btn("Remove", () => { others.splice(others.indexOf(r.u), 1); writeList(NODES_KEY, others); renderOthers(selfStatus); }, { size: "small", kind: "ghost" });
      const open = btn("Open console", () => { savePrefs({ url: r.u.replace(/\/+$/, "") }); location.reload(); }, { size: "small" });
      if (r.e) { rows.push([el("span", {}, r.u), "-", statusDot("bad", "unreachable"), "-", "-", el("span", { class: "muted" }, String(r.e.message || r.e)), el("div", { class: "row tight" }, open, act)]); continue; }
      const s = r.s; const rf = s.raft;
      rows.push([el("span", {}, r.u), rf ? chip(`node ${rf.node}`, "neutral") : "-", rf ? chip(rf.role, roleKind(rf.role)) : chip(s.mode, "neutral"), rf ? formatNumber(rf.commitIndex) : "-", rf ? formatNumber(rf.appliedIndex) : "-", s.readOnly ? chip("read-only", "warn") : chip("writable", "ok"), el("div", { class: "row tight" }, open, act)]);
    }
    setStatus(othersBox, el("div", { class: "stack" }, table(["Node (HTTP)", "Id", "Role", { label: "Commit", num: true }, { label: "Applied", num: true }, "Writes", ""], rows), el("div", { class: "row" }, field("Add another node's HTTP address", otherInput), btn("Add", () => { const u = otherInput.value.trim(); if (!/^https?:\/\//.test(u)) { toast("Enter a full URL such as http://127.0.0.1:7820", "bad"); return; } if (!others.includes(u)) { others.push(u); writeList(NODES_KEY, others); } otherInput.value = ""; renderOthers(selfStatus); }, { icon: "plus" })), el("p", { class: "muted" }, "Other nodes must allow cross-origin requests (every mmdb server does) and accept this session's token or run in open-access mode.")));
  };

  const renderRaft = (s) => {
    const rf = s.raft;
    const lag = Math.max(0, (rf.commitIndex || 0) - (rf.appliedIndex || 0));
    const durableLag = Math.max(0, (rf.appliedIndex || 0) - (rf.durableAppliedIndex || 0));
    setStatus(banner, s.readOnly
      ? el("div", { class: "banner warn" }, statusDot("warn", `This node is a ${rf.role}: writes are redirected to the leader`), el("span", { class: "spacer" }), s.leader ? el("code", {}, `leader ${s.leader.id} @ ${s.leader.addr}`) : el("span", {}, "no leader elected yet"))
      : el("div", { class: "banner ok" }, statusDot("ok", "This node is the leader and accepts writes"), el("span", { class: "spacer" }), el("code", {}, `term ${rf.term}`)));
    setStatus(summary, el("div", { class: "kpis" }, kpi(rf.role, "role"), kpi(rf.term, "term"), kpi(s.leader ? s.leader.id : "none", "leader"), kpi(rf.commitIndex, "commit index"), kpi(rf.appliedIndex, "applied index", lag ? `${formatNumber(lag)} behind commit` : "caught up"), kpi(rf.lastIndex, "last log index"), kpi(rf.pending, "pending proposals"), kpi(formatBytes(rf.logBytes || 0), "log size", `floor ${formatNumber(rf.firstIndex)}, snapshot ${formatNumber(rf.snapshotIndex)}`)));
    // Node cards: self plus peers (match index known only on the leader)
    const peers = rf.peers || Object.keys(rf.matchIndex || {}).map((id) => ({ id: Number(id), addr: "" }));
    const isLeader = rf.role === "leader";
    const cards = [];
    cards.push(el("div", { class: "node self" + (isLeader ? " leader" : "") }, el("div", { class: "node-title" }, el("span", {}, `node ${rf.node}`), chip(rf.role, roleKind(rf.role))), el("div", { class: "mono" }, rf.listen || new URL(prefs.url).host), el("div", { class: "muted" }, `applied ${formatNumber(rf.appliedIndex)} of ${formatNumber(rf.commitIndex)}`), bar(rf.appliedIndex, rf.commitIndex)));
    for (const p of peers) {
      const match = rf.matchIndex && rf.matchIndex[String(p.id)];
      const isPeerLeader = s.leader && s.leader.id === p.id;
      const body = isLeader
        ? [el("div", { class: "muted" }, match === undefined ? "no progress reported yet" : `replicated ${formatNumber(match)} of ${formatNumber(rf.lastIndex)}${rf.lastIndex > match ? ` (${formatNumber(rf.lastIndex - match)} behind)` : ""}`), bar(match || 0, rf.lastIndex)]
        : [el("div", { class: "muted" }, isPeerLeader ? "current leader" : "peer (progress is tracked by the leader)")];
      cards.push(el("div", { class: "node" + (isPeerLeader ? " leader" : "") }, el("div", { class: "node-title" }, el("span", {}, `node ${p.id}`), isPeerLeader ? chip("leader", "ok") : chip("peer", "neutral")), el("div", { class: "mono" }, p.addr || ""), ...body));
    }
    setStatus(nodesBox, el("div", { class: "nodes" }, cards));
    setStatus(logBox, el("div", { class: "kv-grid" }, kvRow("First index (compaction floor)", formatNumber(rf.firstIndex)), kvRow("Snapshot index / term", `${formatNumber(rf.snapshotIndex)} / ${formatNumber(rf.snapshotTerm)}`), kvRow("Durable applied index", `${formatNumber(rf.durableAppliedIndex)}${durableLag ? ` (${formatNumber(durableLag)} not yet fsynced)` : ""}`), kvRow("Entries kept behind the floor", formatNumber(rf.keepTail)), kvRow("Pending proposals", formatNumber(rf.pending)), kvRow("Peers", String(peers.length))));
    setStatus(raw, el("details", {}, el("summary", {}, "Raw cluster status"), jsonView(s)));
  };

  const renderStandalone = (s) => {
    setStatus(banner, el("div", { class: "banner ok" }, statusDot("ok", "Standalone server: a single node, no replication configured"), el("span", { class: "spacer" }), s && s.readOnly ? chip("read-only", "warn") : chip("writable", "ok")));
    setStatus(summary, el("div", { class: "stack" }, el("p", {}, "To replicate this store, start three or more nodes with Raft flags. Each node is a full mmdb server; the one elected leader accepts writes and followers serve reads. Clients that write to a follower get a 503 with the leader address in the ", el("code", {}, "x-mmdb-leader"), " header, and the JS client follows it."),
      el("pre", { class: "code" }, STARTUP_CMDS),
      el("div", { class: "row" }, btn("Copy commands", () => copyText(STARTUP_CMDS), { size: "small", icon: "copy" }), el("span", { class: "muted" }, "Then add the other nodes' HTTP addresses below to watch the whole cluster from this console."))));
    setStatus(nodesBox, empty("No peers: this node runs alone."));
    setStatus(logBox, el("span", { class: "muted" }, "Raft log statistics appear when replication is enabled."));
    setStatus(raw, s ? el("details", {}, el("summary", {}, "Raw cluster status"), jsonView(s)) : null);
  };

  let timer = null; let loading_ = false;
  const load = async () => {
    if (loading_) return; loading_ = true;
    refreshBtn.disabled = true;
    let s = null;
    try {
      s = await db.cluster();
      if (s.mode === "raft" && s.raft) renderRaft(s); else renderStandalone(s);
    } catch (e) {
      if (isStatus(e, 404)) { setStatus(banner, notice("This server build has no /v1/cluster/status endpoint; upgrade the server to see Raft state here.", "warn")); renderStandalone(null); }
      else { setStatus(banner, errorBox(e)); setStatus(summary, empty("Could not load the cluster status.")); setStatus(nodesBox, null); setStatus(logBox, null); }
    }
    try { await renderOthers(s); } catch (e) { setStatus(othersBox, errorBox(e)); }
    refreshBtn.disabled = false; loading_ = false;
  };
  auto.addEventListener("change", () => { if (timer) { clearInterval(timer); timer = null; } if (auto.checked) timer = setInterval(load, 3000); });
  root.addEventListener("view-leave", () => { if (timer) clearInterval(timer); });

  root.appendChild(banner);
  root.appendChild(summary);
  root.appendChild(el("div", { class: "grid-2" }, card("Nodes", nodesBox), card("Raft log", logBox)));
  root.appendChild(card("Whole cluster (other nodes' HTTP addresses)", othersBox));
  root.appendChild(raw);
  load();
};

const STARTUP_CMDS = `# three nodes on one machine (HTTP 7810/7820/7830, Raft 7910/7920/7930)
mmdb serve ./node1 --listen 127.0.0.1:7810 --raft-id 1 --raft-listen 127.0.0.1:7910 --raft-peers "2=127.0.0.1:7920,3=127.0.0.1:7930"
mmdb serve ./node2 --listen 127.0.0.1:7820 --raft-id 2 --raft-listen 127.0.0.1:7920 --raft-peers "1=127.0.0.1:7910,3=127.0.0.1:7930"
mmdb serve ./node3 --listen 127.0.0.1:7830 --raft-id 3 --raft-listen 127.0.0.1:7930 --raft-peers "1=127.0.0.1:7910,2=127.0.0.1:7920"`;

const kvRow = (k, v) => el("div", { class: "kv" }, el("span", { class: "kv-k" }, k), el("span", { class: "kv-v mono" }, v));
function bar(value, total) {
  const pct = total > 0 ? Math.min(100, Math.round((100 * (value || 0)) / total)) : 100;
  const kind = pct >= 100 ? "" : pct >= 90 ? "warn" : "bad";
  return el("div", { class: `bar ${kind}`, role: "progressbar", "aria-valuenow": String(pct), "aria-valuemin": "0", "aria-valuemax": "100", title: `${pct}%` }, el("span", { style: `width:${pct}%` }));
}

// ------------------------------------------------------------ sharding

views.sharding = (root) => {
  const refreshBtn = btn("Refresh", () => load(), { icon: "refresh" });
  root.appendChild(head("Sharding", "A router spreads collections over independent mmdb servers by hashing each document's _id, forwards every request to the shard that owns the key, and merges results of scans and aggregations. This view reads a router's topology and the health and size of each shard.", [refreshBtn]));
  const banner = el("div");
  const topoBox = el("div", {}, skeleton(3));
  const routerUrl = el("input", { id: "sh-router", value: localStorage.getItem(ROUTER_KEY) || "", placeholder: "http://127.0.0.1:7795", "aria-label": "Router URL" });
  const detail = el("div");

  const renderTopology = (t, source) => {
    const shards = t.shards || [];
    const healthy = shards.filter((s) => s.healthy).length;
    setStatus(banner, el("div", { class: `banner ${healthy === shards.length ? "ok" : healthy ? "warn" : "bad"}` }, statusDot(healthy === shards.length ? "ok" : healthy ? "warn" : "bad", `${source}: ${shards.length} shard(s), ${healthy} healthy`), el("span", { class: "spacer" }), el("code", {}, t.placement || "")));
    const totals = shards.reduce((a, s) => { const st = s.stats || {}; a.cols += st.collections || 0; a.bytes += (st.segment_bytes || 0) + (st.memtable_bytes || 0); a.writes += st.writes || 0; return a; }, { cols: 0, bytes: 0, writes: 0 });
    setStatus(topoBox, el("div", { class: "stack" },
      el("div", { class: "kpis" }, kpi(shards.length, "shards"), kpi(healthy, "healthy"), kpi(totals.cols, "collections (all shards)"), kpi(formatBytes(totals.bytes), "stored (all shards)"), kpi(totals.writes, "writes since start")),
      table(["Shard", "URL", "Health", { label: "Collections", num: true }, { label: "Stored", num: true }, { label: "Writes", num: true }, "Version", ""], shards.map((s) => { const st = s.stats || {}; return [chip(`#${s.index}`, "neutral"), el("code", {}, s.url), s.healthy ? statusDot("ok", "healthy") : statusDot("bad", "down"), st.collections !== undefined ? formatNumber(st.collections) : "-", st.segment_bytes !== undefined ? formatBytes((st.segment_bytes || 0) + (st.memtable_bytes || 0)) : "-", st.writes !== undefined ? formatNumber(st.writes) : "-", st.version || "-", btn("Open console", () => { savePrefs({ url: s.url.replace(/\/+$/, "") }); location.reload(); }, { size: "small" })]; }), { emptyText: "The router has no shards configured" }),
      el("details", {}, el("summary", {}, "Raw topology"), jsonView(t))));
  };
  const renderSingle = () => {
    setStatus(banner, el("div", { class: "banner ok" }, statusDot("ok", "This address is a single server (not a router)"), el("span", { class: "spacer" }), el("span", { class: "muted" }, new URL(prefs.url).host)));
    setStatus(topoBox, el("div", { class: "stack" },
      el("p", {}, "Start a router in front of two or more servers to shard. The router is stateless: it hashes ", el("code", {}, "_id"), " to pick a shard, scatters collection-wide requests to every shard and gathers the results. Point clients (and this console) at the router."),
      el("pre", { class: "code" }, ROUTER_CMDS),
      el("div", { class: "row" }, btn("Copy commands", () => copyText(ROUTER_CMDS), { size: "small", icon: "copy" })),
      el("p", { class: "muted" }, "Not routed: blobs, change streams, live pipelines and offline sync (use a shard's own address for those).")));
  };
  const load = async () => {
    refreshBtn.disabled = true;
    try { const t = await db.routerTopology(); renderTopology(t, `This address is a router (${new URL(prefs.url).host})`); }
    catch (e) { if (isStatus(e, 404)) renderSingle(); else { setStatus(banner, errorBox(e)); setStatus(topoBox, empty("Could not read the topology.")); } }
    refreshBtn.disabled = false;
  };
  const inspect = async () => {
    const u = routerUrl.value.trim().replace(/\/+$/, "");
    if (!/^https?:\/\//.test(u)) { setStatus(detail, errorBox("Enter the router's full URL, for example http://127.0.0.1:7795")); return; }
    localStorage.setItem(ROUTER_KEY, u);
    setStatus(detail, loading("Reading topology"));
    try {
      const t = await fetchNode(u, "/v1/router/topology");
      const shards = t.shards || [];
      setStatus(detail, el("div", { class: "stack" },
        el("div", { class: "row" }, chip(`${shards.length} shard(s)`, "neutral"), chip(`${shards.filter((s) => s.healthy).length} healthy`, "ok"), el("code", {}, t.placement || ""), el("span", { class: "spacer" }), btn("Use this router in the console", () => { savePrefs({ url: u }); location.reload(); }, { kind: "primary", size: "small" })),
        table(["Shard", "URL", "Health", { label: "Collections", num: true }, { label: "Stored", num: true }], shards.map((s) => { const st = s.stats || {}; return [chip(`#${s.index}`, "neutral"), el("code", {}, s.url), s.healthy ? statusDot("ok", "healthy") : statusDot("bad", "down"), st.collections !== undefined ? formatNumber(st.collections) : "-", st.segment_bytes !== undefined ? formatBytes((st.segment_bytes || 0) + (st.memtable_bytes || 0)) : "-"]; }), { emptyText: "No shards" })));
    } catch (e) { setStatus(detail, errorBox(e.status === 404 ? `${u} answers but is not a router (no /v1/router/topology)` : e)); }
  };
  routerUrl.addEventListener("keydown", (e) => { if (e.key === "Enter") inspect(); });
  root.appendChild(banner);
  root.appendChild(card("Topology", topoBox));
  root.appendChild(card("Inspect a router", el("div", { class: "stack" }, el("div", { class: "row" }, field("Router URL", routerUrl), btn("Inspect", inspect, { icon: "search", kind: "primary" })), detail)));
  load();
  if (routerUrl.value) inspect();
};

const ROUTER_CMDS = `# two shards and a router
mmdb serve ./shard-a --listen 127.0.0.1:7791
mmdb serve ./shard-b --listen 127.0.0.1:7792
mmdb router --shards http://127.0.0.1:7791,http://127.0.0.1:7792 --listen 127.0.0.1:7795   # add --token <secret> to protect it`;

// ------------------------------------------------------------ metrics

views.cluster = (root) => {
  const refreshBtn = btn("Refresh", () => load(), { icon: "refresh" });
  root.appendChild(head("Metrics", "Engine statistics and the OpenMetrics endpoint scraped by Prometheus-compatible collectors, plus a write probe that tells whether this node currently accepts writes.", [refreshBtn]));
  const statsBox = el("div", {}, skeleton(2)); const metricsBox = el("div", {}, skeleton(5)); const roBox = el("div", {}, skeleton(1));
  const filter = el("input", { type: "search", id: "mt-filter", placeholder: "Filter metrics", "aria-label": "Filter metrics" });
  let metricRows = [];
  const renderMetrics = () => {
    const q = filter.value.trim().toLowerCase();
    const rows = metricRows.filter((r) => !q || r[0].toLowerCase().includes(q)).map((r) => [el("code", {}, r[0]), el("span", { class: "mono" }, r[1])]);
    setStatus(metricsBox, table(["Metric", { label: "Value", num: true }], rows, { emptyText: metricRows.length ? "No metric matches the filter" : "No mmdb_ metrics in the response" }));
  };
  filter.addEventListener("input", renderMetrics);
  const load = async () => {
    refreshBtn.disabled = true;
    try { const s = await call({ stats: true }); setStatus(statsBox, el("div", { class: "stack" }, el("div", { class: "kpis" }, kpi(s.collections ?? "?", "collections"), kpi(s.indexes ?? "?", "indexes"), kpi((s.segments_l0 || 0) + (s.segments_l1 || 0), "segments"), kpi(formatBytes(s.segment_bytes || 0), "segment bytes"), kpi(formatBytes(s.memtable_bytes || 0), "memtable"), kpi(s.writes ?? "?", "writes since start"), kpi(s.livePipelines ?? 0, "live pipelines"), kpi(s.open_snapshots ?? 0, "open snapshots")), el("div", { class: "muted mono" }, `actor ${s.actor}  hlc ${s.hlc}  version ${s.version}`), el("details", {}, el("summary", {}, "All statistics"), jsonView(s)))); }
    catch (e) { setStatus(statsBox, errorBox(e)); }
    try {
      const r = await db.raw("GET", "/metrics"); const text = await r.text();
      metricRows = text.split("\n").filter((l) => l.startsWith("mmdb_") && !l.includes("_bucket")).map((l) => { const i = l.lastIndexOf(" "); return [l.slice(0, i), l.slice(i + 1)]; });
      renderMetrics();
    } catch (e) { setStatus(metricsBox, isStatus(e, 404) ? notice("Metrics are disabled on this server (started without /metrics).", "warn") : errorBox(e)); }
    try {
      await call({ put: "_ui_probe", key: "probe", value: new Date().toISOString(), ttl: "1m" });
      setStatus(roBox, el("div", { class: "row" }, statusDot("ok", "accepts writes"), el("span", { class: "muted" }, "Standalone server or Raft leader.")));
    } catch (e) {
      if (isStatus(e, 503)) setStatus(roBox, el("div", { class: "row" }, statusDot("warn", "read-only follower"), el("span", {}, e.message), btn("Replication", () => { location.hash = "#replication"; }, { size: "small" })));
      else if (isStatus(e, 403)) setStatus(roBox, el("div", { class: "row" }, statusDot("neutral", "unknown"), el("span", { class: "muted" }, "Your role cannot write the probe.")));
      else setStatus(roBox, errorBox(e));
    }
    refreshBtn.disabled = false;
  };
  root.appendChild(card("Engine", statsBox));
  root.appendChild(card("Write availability", roBox));
  root.appendChild(card(el("div", { class: "row" }, el("h2", {}, "Metrics"), filter), metricsBox, [btn("Open /metrics", () => window.open(`${db.baseUrl()}/metrics`, "_blank", "noopener"), { size: "small" })]));
  load();
};

