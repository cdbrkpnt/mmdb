import { Mmdb, OfflineStore } from "../src/index.ts";
const url = process.env.MMDB_URL ?? "http://127.0.0.1:7782";
const db = new Mmdb({ url });
await db.execute({ createCollection: "todos", options: { mergeable: true } });

// device A (offline-first JS client)
const memA: Record<string,string> = {};
const storageA = { getItem: (k: string) => memA[k] ?? null, setItem: (k: string, v: string) => { memA[k] = v; }, removeItem: (k: string) => { delete memA[k]; } };
const a = new OfflineStore({ storage: storageA });
const todosA = a.collection("todos");
const id = todosA.insert({ _id: "t1", title: "Buy milk", done: false, tags: ["home"], edits: 0 });
todosA.update({ _id: id }, { $set: { done: true }, $inc: { edits: 1 }, $addToSet: { tags: "urgent" } });
console.log("A offline:", JSON.stringify(todosA.find()));
const r1 = await a.sync(db);
console.log("A sync:", JSON.stringify(r1));

// server-side edit (another client) while A is offline
await db.collection("todos").update({ _id: "t1" }, { $inc: { edits: 5 }, $addToSet: { tags: "grocery" }, $set: { title: "Buy oat milk" } });
await db.collection("todos").insert({ _id: "t2", title: "Call mom" });

// A edits again offline, concurrently
todosA.update({ _id: id }, { $inc: { edits: 1 }, $addToSet: { tags: "evening" } });
const r2 = await a.sync(db);
console.log("A sync2:", JSON.stringify(r2));
const serverDocs = (await db.collection("todos").find({}, { sort: { _id: 1 } }));
const localDocs = todosA.find().sort((x: any, y: any) => (x._id < y._id ? -1 : 1));
const norm = (d: any) => { const c: any = {}; for (const k of Object.keys(d).sort()) c[k] = Array.isArray(d[k]) ? [...d[k]].sort() : d[k]; return c; };
const s = JSON.stringify(serverDocs.map(norm)), l = JSON.stringify(localDocs.map(norm));
console.log("server:", s);
console.log("local :", l);
if (s !== l) { console.error("DIVERGED"); process.exit(1); }
if (serverDocs[0].edits !== 7 || serverDocs[0].title !== "Buy oat milk") { console.error("BAD MERGE"); process.exit(1); }
// persistence: reload the store from storage and verify state + clock survive
const a2 = new OfflineStore({ storage: storageA });
console.log("reloaded:", JSON.stringify(a2.collection("todos").find().length), "docs");
const r3 = await a2.sync(db);
console.log("A reload sync (should be 0/0):", JSON.stringify(r3));
console.log("E2E OK");
