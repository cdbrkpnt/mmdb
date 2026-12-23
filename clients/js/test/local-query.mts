import { OfflineStore } from "../src/index.ts";
const s = new OfflineStore({});
const c = s.collection("orders");
for (let i = 0; i < 50; i++) c.insert({ _id: i, cust: "c" + (i % 3), total: i * 2.5, tags: i % 2 ? ["odd"] : ["even", "x"], ts: new Date(Date.UTC(2026, 11, 20, Math.floor(i / 10), 15)).toISOString(), emb: [Math.cos(i), Math.sin(i)] });
const f = c.find({ total: { $gte: 100 }, tags: "odd" }, { sort: { total: -1 }, limit: 2, projection: { cust: 1, total: 1 } });
console.log("find:", JSON.stringify(f));
const g = c.aggregate([{ $match: { tags: "even" } }, { $group: { _id: "$cust", sum: { $sum: "$total" }, n: { $count: {} } } }, { $sort: { sum: -1 } }]);
console.log("group:", JSON.stringify(g));
const w = c.aggregate([{ $window: { $timeBucket: { path: "ts", size: "1h", output: { revenue: { $sum: "$total" } } } } }]);
console.log("buckets:", w.length, JSON.stringify(w[0]));
const k = c.aggregate([{ $knn: { path: "emb", query: [1, 0], k: 2 } }, { $project: { _id: 1, _distance: 1 } }]);
console.log("knn:", JSON.stringify(k));
console.log("text:", c.count({ $text: "odd" }), c.count({ cust: { $regex: "^c[12]$" } }));
if (f.length !== 2 || g.length !== 3 || w.length !== 5 || k[0]._id !== 0) { console.error("LOCAL QUERY FAIL"); process.exit(1); }
console.log("LOCAL QUERY OK");
