import { Mmdb, OfflineStore } from "../vendor/mmdb-client.js";
const db = new Mmdb({ url: process.env.MMDB_URL ?? "http://127.0.0.1:7790" });
const out = [];
const ok = (name, cond) => { out.push(`${cond ? "ok  " : "FAIL"} ${name}`); if (!cond) process.exitCode = 1; };
ok("ping", (await db.ping()).ok === true);
// auth: tolerate servers without /v1/auth (404) and open-access servers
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
}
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
await db.execute({ createCollection: "ui_todos", options: { mergeable: true } }).catch(() => {});
const store = new OfflineStore({});
const fullTodos = dbsAvailable ? "default.ui_todos" : "ui_todos"; // sync and change streams use full collection names
const todos = store.collection(fullTodos);
todos.insert({ _id: "t1", title: "offline", done: false, tags: [] });
todos.update({ _id: "t1" }, { $set: { done: true }, $inc: { edits: 1 }, $addToSet: { tags: "a" } });
ok("local find", todos.find({ done: true }).length === 1);
ok("local aggregate", todos.aggregate([{ $group: { _id: null, n: { $count: {} } } }])[0].n === 1);
const s1 = await store.sync(db, [fullTodos]);
await db.collection("ui_todos").update({ _id: "t1" }, { $inc: { edits: 5 }, $addToSet: { tags: "b" } });
const s2 = await store.sync(db, [fullTodos]);
const srv = await db.collection("ui_todos").findOne({ _id: "t1" });
const loc = todos.findOne({ _id: "t1" });
ok("sync pushed/pulled", s1.pushed === 4 && s2.pulled >= 2);
ok("converged", srv.edits === 6 && loc.edits === 6 && [...srv.tags].sort().join() === [...loc.tags].sort().join());
ok("stats", typeof (await db.stats()).actor === "string");
ok("metrics", (await (await db.raw("GET", "/metrics")).text()).includes("mmdb_"));
ok("time travel asOf", (await db.execute({ find: "ui_users", filter: { _id: "u1" }, asOf: new Date(Date.now() + 60000).toISOString() })).docs.length === 1);
await db.execute({ dropCollection: "ui_users" }); await db.execute({ dropCollection: "ui_todos" }); await db.execute({ dropCollection: "ui_kv" });
console.log(out.join("\n"));
console.log(process.exitCode ? "WEB CLIENT CHECK FAILED" : "WEB CLIENT CHECK OK");
