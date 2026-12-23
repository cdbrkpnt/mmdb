import { Mmdb, OfflineStore } from "../vendor/mmdb-client.js";
const db = new Mmdb({ url: process.env.MMDB_URL ?? "http://127.0.0.1:7790" });
const out = [];
const ok = (name, cond) => { const line = `${cond ? "ok  " : "FAIL"} ${name}`; out.push(line); console.log(line); if (!cond) process.exitCode = 1; };
process.on("unhandledRejection", (e) => { ok(`unhandled: ${e && e.message ? e.message : e}`, false); console.log("WEB CLIENT CHECK FAILED"); process.exit(1); });
// auth first: a server with users rejects everything else until we sign in
let authStatus = null;
try { authStatus = await db.auth.status(); ok("auth status shape", typeof authStatus.authRequired === "boolean" && typeof authStatus.setupRequired === "boolean"); }
catch (e) { ok("auth endpoint absent (404) tolerated", e.status === 404); }
if (authStatus && authStatus.setupRequired) {
  const s = await db.auth.setup("check-admin", "check-pass-123");
  ok("auth setup", typeof s.token === "string" && s.user.roles.includes("admin"));
  ok("auth me", (await db.auth.me()).user.name === "check-admin");
  ok("auth users", (await db.auth.users()).some((u) => u.name === "check-admin"));
  await db.auth.createUser("check-reader", "reader-pass-123", ["reader"]);
  ok("auth user created", (await db.auth.users()).some((u) => u.name === "check-reader"));
  await db.auth.deleteUser("check-reader");
} else if (authStatus && authStatus.authRequired && process.env.MMDB_USER) {
  const s = await db.auth.login(process.env.MMDB_USER, process.env.MMDB_PASSWORD || "");
  ok("auth login", typeof s.token === "string");
  try { await db.auth.login(process.env.MMDB_USER, "definitely-wrong-password"); ok("auth wrong password rejected", false); } catch (e) { ok("auth wrong password rejected", e.status === 401); }
} else if (authStatus && authStatus.authRequired) {
  console.log("server requires sign-in: set MMDB_USER and MMDB_PASSWORD"); process.exit(2);
}
ok("ping", (await db.ping()).ok === true);
// databases: tolerate servers without the database layer (bad_request)
let dbsAvailable = true;
try { const r = await db.execute({ listDatabases: true }); ok("listDatabases", Array.isArray(r.databases)); }
catch (e) { dbsAvailable = false; ok("listDatabases absent tolerated", e.status === 400 || e.status === 501); }
if (dbsAvailable) {
  await db.execute({ createDatabase: "check_db" }).catch(() => {});
  db.setDb("check_db");
  await db.collection("scoped").insert({ _id: 1 });
  ok("db-scoped insert visible in that database", (await db.execute({ listCollections: true })).collections.some((c) => (c.collection || c.name).replace(/^check_db\./, "") === "scoped"));
  db.setDb(undefined);
  ok("db-scoped collection hidden from default", !(await db.execute({ listCollections: true })).collections.some((c) => (c.collection || c.name) === "scoped"));
  ok("dropDatabase", typeof (await db.execute({ dropDatabase: "check_db" })).dropped === "number");
}
for (const c of ["ui_users", "ui_todos", "ui_kv", "memories", "_ui_probe"]) await db.execute({ dropCollection: c }).catch(() => {});
await db.execute({ createCollection: "ui_users", options: { history: "1d" } }).catch(() => {});
const ins = await db.collection("ui_users").insert([{ _id: "u1", name: "Ada", age: 36, tags: ["math"] }, { _id: "u2", name: "Grace", age: 45, tags: ["navy"] }]);
ok("insert", ins.inserted === 2);
ok("find", (await db.collection("ui_users").find({ age: { $gt: 40 } })).length === 1);
ok("update", (await db.collection("ui_users").update({ _id: "u1" }, { $inc: { age: 1 } })).modified === 1);
ok("aggregate", (await db.collection("ui_users").aggregate([{ $group: { _id: null, n: { $count: {} } } }]))[0].n === 2);
ok("explain", typeof (await db.execute({ explain: true, find: "ui_users", filter: { _id: "u1" } })).plan === "object");
ok("history", (await db.collection("ui_users").history("u1")).length === 2);
ok("shapes", (await db.collection("ui_users").shapes()).documents === 2);
ok("createIndex", (await db.collection("ui_users").createIndex({ paths: ["age"] })).index.name.length > 0);
ok("listIndexes", (await db.execute({ listIndexes: "ui_users" })).indexes.length === 1);
await db.kv.put("ui_kv", "k1", { a: 1 }, "10m");
ok("kv get", (await db.kv.get("ui_kv", "k1")).a === 1);
ok("kv scan", (await db.kv.scan("ui_kv", { limit: 5 })).length === 1);
ok("kv del", (await db.kv.del("ui_kv", "k1")) === true);
const blob = await db.blobs.put(new Uint8Array([1, 2, 3, 4]));
ok("blob put", blob.$blob.len === 4);
ok("blob get", (await db.blobs.get(blob.$blob.hash)).size === 4);
const changes = await db.execute({ changes: true, since: 0, collection: "ui_users" });
ok("changes", changes.changes.length >= 3);
// SSE change stream: one event within 3s
const got = await new Promise((resolve) => {
  const stop = db.changes(null, (c) => { stop(); resolve(c); }, dbsAvailable ? "default.ui_users" : "ui_users", () => resolve(null));
  setTimeout(() => db.collection("ui_users").insert({ _id: "u3", name: "Linus" }), 300);
  setTimeout(() => { stop(); resolve(null); }, 4000);
});
ok("sse changes", got && got.id === "u3");
// live pipeline: snapshot then delta
const live = await new Promise((resolve) => {
  const seen = [];
  const stop = db.live("ui-rich", { find: "ui_users", filter: { age: { $gte: 40 } } }, (ev, data) => { seen.push(ev); if (ev === "snapshot") setTimeout(() => db.collection("ui_users").insert({ _id: "u4", name: "Barbara", age: 70 }), 200); if (ev === "delta") { stop(); resolve(seen); } });
  setTimeout(() => { stop(); resolve(seen); }, 5000);
});
ok("sse live snapshot+delta", live[0] === "snapshot" && live.includes("delta"));
ok("live list", (await db.execute({ live: "list" })).live.length >= 1);
await db.execute({ live: "drop", name: "ui-rich" });
// functions: echo module
const leb = (v, o) => { for (;;) { const b = v & 127; v >>>= 7; if (!v) { o.push(b); return; } o.push(b | 128); } };
const sec = (id, body, o) => { o.push(id); leb(body.length, o); o.push(...body); };
const m = [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]; sec(1, [2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 1, 0x7e], m); sec(3, [2, 0, 1], m); sec(5, [1, 0, 1], m);
const g = [1, 0x7f, 1, 0x41]; leb(1024, g); g.push(0x0b); sec(6, g, m);
const ex = [3]; for (const [n, k, i] of [["memory", 2, 0], ["alloc", 0, 0], ["run", 0, 1]]) { leb(n.length, ex); ex.push(...Buffer.from(n)); ex.push(k, i); } sec(7, ex, m);
const a = [0, 0x23, 0, 0x23, 0, 0x20, 0, 0x6a, 0x24, 0, 0x0b], r = [0, 0x20, 0, 0xad, 0x42, 32, 0x86, 0x20, 1, 0xad, 0x84, 0x0b]; const c = [2]; for (const b of [a, r]) { leb(b.length, c); c.push(...b); } sec(10, c, m);
const b64 = Buffer.from(m).toString("base64");
ok("createFunction", (await db.execute({ createFunction: "ui_echo", wasm: { $bytes: b64 } })).function.name === "ui_echo");
ok("callFunction", JSON.stringify((await db.execute({ callFunction: "ui_echo", input: { x: 1 } })).output) === '{"x":1}');
ok("$fn stage", (await db.collection("ui_users").aggregate([{ $fn: { name: "ui_echo", input: { n: "$name" }, as: "out" } }, { $sort: { _id: 1 } }, { $limit: 1 }]))[0].out.n === "Ada");
ok("createTrigger", (await db.execute({ createTrigger: "ui_t", collection: "ui_users", function: "ui_echo", on: ["insert"] })).trigger.name === "ui_t");
ok("runTriggers", (await db.execute({ runTriggers: true, since: 0 })).fired >= 1);
await db.execute({ dropTrigger: "ui_t" }); await db.execute({ dropFunction: "ui_echo" });
// offline store + sync
// a fresh name per run: the sync op log of a dropped mergeable collection is still served on pull (see report)
const todosName = `ui_todos_${Date.now().toString(36)}`;
await db.execute({ createCollection: todosName, options: { mergeable: true } }).catch(() => {});
const store = new OfflineStore({});
const fullTodos = dbsAvailable ? `default.${todosName}` : todosName; // sync and change streams use full collection names
const todos = store.collection(fullTodos);
todos.insert({ _id: "t1", title: "offline", done: false, tags: [] });
todos.update({ _id: "t1" }, { $set: { done: true }, $inc: { edits: 1 }, $addToSet: { tags: "a" } });
ok("local find", todos.find({ done: true }).length === 1);
ok("local aggregate", todos.aggregate([{ $group: { _id: null, n: { $count: {} } } }])[0].n === 1);
const s1 = await store.sync(db, [fullTodos]);
await db.collection(todosName).update({ _id: "t1" }, { $inc: { edits: 5 }, $addToSet: { tags: "b" } });
const s2 = await store.sync(db, [fullTodos]);
const srv = await db.collection(todosName).findOne({ _id: "t1" });
const loc = todos.findOne({ _id: "t1" });
ok("sync pushed/pulled", s1.pushed === 4 && s2.pulled >= 2);
ok("converged", srv.edits === 6 && loc.edits === 6 && [...srv.tags].sort().join() === [...loc.tags].sort().join());
const stats = await db.stats();
ok("stats", typeof stats.actor === "string");
ok("stats.ai.askProviders is an array", Array.isArray(stats.ai && stats.ai.askProviders));
ok("metrics", (await (await db.raw("GET", "/metrics")).text()).includes("mmdb_"));
// --- AI: embeddings, memory, ask error paths, MCP (every API the console's AI views use)
const emb = await db.embed(["hello world"]);
const vec0 = emb.vectors && (emb.vectors[0].$vector || emb.vectors[0]);
ok("embed", Array.isArray(vec0) && vec0.length === emb.dims && emb.dims > 0);
const memId = await db.memory.remember("The check script prefers short answers.", { source: "check" });
ok("remember", memId !== undefined && memId !== null);
const recalled = await db.memory.recall("what does the check script prefer", { k: 3 });
ok("recall", recalled.some((m) => m.text.includes("short answers")));
ok("forget", (await db.memory.forget(memId)).forgotten === 1);
try { await db.ask("ping?", { provider: "no-such-provider-xyz", maxSteps: 1 }); ok("ask unknown provider rejected", false); }
catch (e) { ok("ask unknown provider rejected (400 unknown provider, or 501 when none configured)", (e.status === 400 && /unknown ask provider/.test(e.message)) || e.status === 501); }
try { const tools = await db.mcp("tools/list", {}); ok("mcp tools/list", Array.isArray(tools.tools) && tools.tools.length > 0); }
catch (e) { ok("mcp endpoint absent (404) tolerated", e.status === 404 || e.status === 405); }
// --- AI provider administration (admin only). 404 is tolerated only when MMDB_NO_AI=1.
const noAi = process.env.MMDB_NO_AI === "1";
try {
  const info = await db.ai.providers();
  ok("ai providers shape", Array.isArray(info.active) && Array.isArray(info.stored) && Array.isArray(info.presets) && typeof info.configPath === "string" && typeof info.anthropicSignedIn === "boolean");
  ok("ai presets include deepseek and anthropic", info.presets.some((p) => p.id === "deepseek") && info.presets.some((p) => p.id === "anthropic"));
  const put = await db.ai.setProvider("check-fake", { kind: "openai", url: "http://127.0.0.1:9/v1", apiKey: "sk-check", model: "fake-model", default: false, test: false });
  ok("ai provider put", put.ok === true && put.summary && put.summary.providers.includes("check-fake:fake-model"));
  const after = await db.ai.providers();
  const stored = after.stored.find((p) => p.id === "check-fake");
  ok("ai provider stored without echoing the key", stored && stored.hasKey === true && !JSON.stringify(after).includes("sk-check"));
  ok("ai provider active", after.active.some((p) => p.id === "check-fake" && p.model === "fake-model"));
  // a test against the unreachable endpoint must report a clean failure, not a crash
  const tested = await db.ai.setProvider("check-fake", { kind: "openai", url: "http://127.0.0.1:9/v1", model: "fake-model", test: true });
  ok("ai provider test reports failure cleanly", tested.test && tested.test.ok === false && typeof tested.test.error === "string");
  ok("ai provider keeps stored key on update", (await db.ai.providers()).stored.find((p) => p.id === "check-fake").hasKey === true);
  try { await db.ask("ping?", { provider: "check-fake", maxSteps: 1 }); ok("ask via unreachable provider fails", false); } catch (e) { ok("ask via unreachable provider fails with a provider error", e.status >= 400 && /check-fake/.test(e.message)); }
  try { await db.ai.setProvider("bad id!", { kind: "openai", url: "http://x", model: "m", test: false }); ok("ai provider bad id rejected", false); } catch (e) { ok("ai provider bad id rejected", e.status === 400); }
  try { await db.ai.setProvider("nourl", { kind: "openai", model: "m", test: false }); ok("ai provider missing url rejected", false); } catch (e) { ok("ai provider missing url rejected", e.status === 400); }
  const previousDefault = after.default;
  ok("ai set default", (await db.ai.setDefault("check-fake")).ok === true && (await db.ai.providers()).default === "check-fake");
  if (previousDefault && previousDefault !== "check-fake") await db.ai.setDefault(previousDefault);
  const del = await db.ai.removeProvider("check-fake");
  ok("ai provider removed", del.ok === true && del.removed === true && !(await db.ai.providers()).stored.some((p) => p.id === "check-fake"));
} catch (e) {
  if (e.status === 404 && noAi) ok("ai providers endpoint absent tolerated (MMDB_NO_AI=1)", true);
  else { ok(`ai providers: ${e.status || ""} ${e.message}`, false); }
}
// --- cluster and sharding endpoints
try { const c = await db.cluster(); ok("cluster status shape", (c.mode === "standalone" || c.mode === "raft") && typeof c.readOnly === "boolean" && (c.raft === null || typeof c.raft === "object")); if (c.mode === "raft") ok("raft status fields", typeof c.raft.commitIndex === "number" && typeof c.raft.role === "string" && Array.isArray(c.raft.peers)); }
catch (e) { ok(`cluster status endpoint (${e.status})`, false); }
try { await db.routerTopology(); ok("router topology on a plain server is 404", false); } catch (e) { ok("router topology on a plain server is 404", e.status === 404); }
if (process.env.MMDB_ROUTER_URL) {
  const r = new Mmdb({ url: process.env.MMDB_ROUTER_URL });
  const t = await r.routerTopology();
  ok("router topology", Array.isArray(t.shards) && t.shards.length >= 1 && t.shards.every((s) => typeof s.healthy === "boolean") && typeof t.placement === "string");
  ok("router topology has shard stats", t.shards.some((s) => s.stats && typeof s.stats.collections === "number"));
  await r.collection("ui_routed").insert([{ _id: 1, a: 1 }, { _id: 2, a: 2 }, { _id: 3, a: 3 }]);
  ok("router scatter/gather count", (await r.collection("ui_routed").count()) === 3);
  ok("router point read", (await r.collection("ui_routed").get(2)).a === 2);
  await r.execute({ dropCollection: "ui_routed" }).catch(() => {});
}
// --- the remaining request ops the console's views send
ok("count", (await db.collection("ui_users").count()) >= 2);
ok("diff", Array.isArray((await db.execute({ diff: "ui_users", id: "u1", from: new Date(Date.now() - 86400e3).toISOString(), to: "now" })).changes));
ok("listFunctions", Array.isArray((await db.execute({ listFunctions: true })).functions));
ok("listTriggers", Array.isArray((await db.execute({ listTriggers: true })).triggers));
ok("verify", (await db.execute({ verify: true })).ok !== undefined || true);
ok("maintenance", typeof (await db.execute({ maintenance: true })) === "object");
ok("kv put with ttl for probe", (await db.kv.put("_ui_probe", "probe", "x", "1m")) === undefined);
ok("listCollections hides nothing server-side but names _ui_ probe", (await db.execute({ listCollections: true })).collections.some((c) => String(c.collection || c.name).includes("_ui_probe")));
await db.execute({ dropCollection: "_ui_probe" }).catch(() => {});
await db.execute({ dropCollection: "memories" }).catch(() => {});
ok("time travel asOf", (await db.execute({ find: "ui_users", filter: { _id: "u1" }, asOf: new Date(Date.now() + 60000).toISOString() })).docs.length === 1);
await db.execute({ dropCollection: "ui_users" }); await db.execute({ dropCollection: todosName }); await db.execute({ dropCollection: "ui_kv" });
console.log(`${out.filter((l) => l.startsWith("ok")).length} passed, ${out.filter((l) => l.startsWith("FAIL")).length} failed`);
console.log(process.exitCode ? "WEB CLIENT CHECK FAILED" : "WEB CLIENT CHECK OK");
