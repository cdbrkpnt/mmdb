/**
 * @mmdb/client
 *
 * Two things live here:
 *  - `Mmdb`: a thin client for the mmdb HTTP API (request documents, KV,
 *    blobs, change streams, live pipelines, sync endpoints).
 *  - `OfflineStore`: an offline-first store for *mergeable* collections.
 *    Writes work with no network, are recorded as CRDT operations, and
 *    converge with the server (and every other replica) on `sync()`.
 *    The merge rules mirror `crates/mmdb-core/src/crdt.rs` exactly.
 */
// ------------------------------------------------------------ JSON types
import { matches as localMatches, applyFindOptions, aggregate as localAggregate } from "./query.js";
export { matches, aggregate as runPipeline, evalExpr, compare } from "./query.js";
export class MmdbError extends Error {
    constructor(status, code, message) {
        super(message);
        this.status = status;
        this.code = code;
        this.name = "MmdbError";
    }
}
// ------------------------------------------------------------ REST client
export class Mmdb {
    constructor(opts) {
        this.url = opts.url.replace(/\/+$/, "");
        this.token = opts.token;
        this.database = opts.db;
        this.f = opts.fetch ?? ((...a) => fetch(...a));
        this.kv = new KvApi(this);
        this.blobs = new BlobApi(this);
        this.auth = new AuthApi(this);
        this.memory = new MemoryApi(this);
        this.ai = new AiAdminApi(this);
    }
    /** Replace the bearer token (after login/logout). */
    setToken(token) {
        this.token = token || undefined;
    }
    getToken() {
        return this.token;
    }
    /** Select the database for unqualified collection names. */
    setDb(db) {
        this.database = db || undefined;
    }
    getDb() {
        return this.database;
    }
    baseUrl() {
        return this.url;
    }
    headers(extra = {}) {
        const h = { ...extra };
        if (this.token)
            h["Authorization"] = `Bearer ${this.token}`;
        return h;
    }
    async raw(method, path, body, headers = {}) {
        const r = await this.f(`${this.url}${path}`, { method, body: body ?? undefined, headers: this.headers(headers) });
        if (!r.ok) {
            let code = "error";
            let message = r.statusText;
            try {
                const j = (await r.json());
                code = j?.error?.code ?? code;
                message = j?.error?.message ?? message;
            }
            catch {
                /* non-JSON error body */
            }
            throw new MmdbError(r.status, code, message);
        }
        return r;
    }
    async json(method, path, body) {
        const r = await this.raw(method, path, body === undefined ? null : JSON.stringify(body), body === undefined ? {} : { "Content-Type": "application/json" });
        return (await r.json());
    }
    /** Execute any request document (adds `db` when one is selected and the request has none). */
    execute(req) {
        const body = this.database && req.db === undefined ? { ...req, db: this.database } : req;
        return this.json("POST", "/v1/db", body);
    }
    collection(name) {
        return new Collection(this, name);
    }
    ping() {
        return this.execute({ ping: true });
    }
    stats() {
        return this.json("GET", "/v1/stats");
    }
    /**
     * Ask a question in natural language. The server's AI provider inspects the
     * collections of the current database, runs request documents (read-only
     * unless `readonly: false`) and answers. Every request it ran comes back
     * in `steps`. Fails with `unsupported` when no AI provider is configured.
     */
    ask(question, opts = {}) {
        const req = { ask: question };
        if (opts.collections)
            req.collections = opts.collections;
        if (opts.maxSteps !== undefined)
            req.maxSteps = opts.maxSteps;
        if (opts.readonly !== undefined)
            req.readonly = opts.readonly;
        if (opts.asOf !== undefined)
            req.asOf = opts.asOf;
        if (opts.db !== undefined)
            req.db = opts.db;
        if (opts.provider !== undefined)
            req.provider = opts.provider;
        if (opts.model !== undefined)
            req.model = opts.model;
        return this.execute(req);
    }
    /** Replication state of this node: `{mode: "standalone"|"raft", readOnly, leader, raft}`. */
    cluster() {
        return this.json("GET", "/v1/cluster/status");
    }
    /** Sharding topology when this address is a router (404 on a plain server). */
    routerTopology() {
        return this.json("GET", "/v1/router/topology");
    }
    /** Embed texts with the server's embedding provider. */
    embed(texts) {
        return this.execute({ embed: texts });
    }
    /** The Model Context Protocol endpoint agents connect to. */
    mcpUrl() {
        return `${this.url}/mcp`;
    }
    /** Send one JSON-RPC request to the MCP endpoint (e.g. `tools/list`). */
    async mcp(method, params = {}) {
        const body = await this.json("POST", "/mcp", { jsonrpc: "2.0", id: Date.now(), method, params });
        if (body && body.error)
            throw new MmdbError(400, "mcp_error", body.error.message);
        return (body && body.result);
    }
    /** Server-sent change stream. Returns a stop function. */
    changes(since, cb, collection, onError) {
        const q = new URLSearchParams();
        if (since !== null && since !== undefined)
            q.set("since", String(since));
        if (collection)
            q.set("collection", collection);
        return this.sse(`/v1/changes?${q}`, "GET", undefined, (ev, data) => {
            if (ev === "change")
                cb(data);
        }, onError);
    }
    /** Subscribe to a live pipeline: `snapshot` once, then `delta`s. */
    live(name, request, cb, onError) {
        return this.sse(`/v1/live/${encodeURIComponent(name)}`, "POST", request, (ev, data) => {
            if (ev === "snapshot" || ev === "delta")
                cb(ev, data);
        }, onError);
    }
    /** Minimal SSE reader over fetch (works for POST too). */
    sse(path, method, body, on, onError) {
        const ctrl = new AbortController();
        (async () => {
            try {
                const r = await this.f(`${this.url}${path}`, {
                    method,
                    body: body ? JSON.stringify(body) : undefined,
                    headers: this.headers(body ? { "Content-Type": "application/json", "Accept": "text/event-stream" } : { "Accept": "text/event-stream" }),
                    signal: ctrl.signal,
                });
                if (!r.ok || !r.body)
                    throw new MmdbError(r.status, "sse", r.statusText);
                const reader = r.body.getReader();
                const dec = new TextDecoder();
                let buf = "";
                for (;;) {
                    const { value, done } = await reader.read();
                    if (done)
                        break;
                    buf += dec.decode(value, { stream: true });
                    let idx;
                    while ((idx = buf.indexOf("\n\n")) >= 0) {
                        const chunk = buf.slice(0, idx);
                        buf = buf.slice(idx + 2);
                        let event = "message";
                        const dataLines = [];
                        for (const line of chunk.split("\n")) {
                            if (line.startsWith("event:"))
                                event = line.slice(6).trim();
                            else if (line.startsWith("data:"))
                                dataLines.push(line.slice(5).trimStart());
                        }
                        if (dataLines.length) {
                            try {
                                on(event, JSON.parse(dataLines.join("\n")));
                            }
                            catch (e) {
                                onError?.(e);
                            }
                        }
                    }
                }
            }
            catch (e) {
                if (!ctrl.signal.aborted)
                    onError?.(e);
            }
        })();
        return () => ctrl.abort();
    }
    // ---- sync endpoints (used by OfflineStore, usable directly)
    syncClock() {
        return this.json("GET", "/v1/sync/clock").then((r) => r.clock ?? r);
    }
    async syncPull(since, collections, limit = 500, filter) {
        const body = { since: since, limit };
        if (collections)
            body.collections = collections;
        if (filter)
            body.filter = filter;
        const r = await this.raw("POST", "/v1/sync/pull", JSON.stringify(body), { "Content-Type": "application/json" });
        // HLC values exceed 2^53: quote them before JSON.parse so no precision is lost.
        const text = (await r.text()).replace(/"hlc":\s*(-?\d{16,})/g, '"hlc":"$1"');
        return JSON.parse(text);
    }
    syncPush(ops) {
        return this.json("POST", "/v1/sync/push", { ops: ops });
    }
}
/** Administration of language-model providers for `ask` (admin role). */
export class AiAdminApi {
    constructor(db) {
        this.db = db;
    }
    providers() {
        return this.db.json("GET", "/v1/ai/providers");
    }
    setProvider(id, input) {
        return this.db.json("PUT", `/v1/ai/providers/${encodeURIComponent(id)}`, input);
    }
    removeProvider(id) {
        return this.db.json("DELETE", `/v1/ai/providers/${encodeURIComponent(id)}`);
    }
    setDefault(id) {
        return this.db.json("POST", "/v1/ai/providers/default", { id });
    }
}
/** Agent memory primitives stored in the `memories` collection of the current database. */
export class MemoryApi {
    constructor(db) {
        this.db = db;
    }
    /** Store a memory; returns its id. The server embeds it when an embedding provider exists. */
    async remember(text, metadata, id) {
        const body = { text };
        if (metadata)
            body.metadata = metadata;
        if (id !== undefined && id !== null)
            body.id = id;
        const r = await this.db.execute({ remember: body });
        return r.id;
    }
    /** Hybrid recall: vector similarity (when embeddings exist) plus text relevance, fused with recency. */
    async recall(query, opts = {}) {
        const body = { query };
        if (opts.k !== undefined)
            body.k = opts.k;
        if (opts.filter)
            body.filter = opts.filter;
        if (opts.recency)
            body.recency = opts.recency;
        const r = await this.db.execute({ recall: body });
        return r.memories || [];
    }
    /** Forget one memory by id, or every memory matching a filter. */
    async forget(idOrFilter) {
        const body = idOrFilter !== null && typeof idOrFilter === "object" && !Array.isArray(idOrFilter) && "filter" in idOrFilter ? { filter: idOrFilter.filter } : { id: idOrFilter };
        return this.db.execute({ forget: body });
    }
}
export class AuthApi {
    constructor(db) {
        this.db = db;
    }
    status() {
        return this.db.json("GET", "/v1/auth/status");
    }
    /** Create the first administrator; only allowed while no users exist. */
    async setup(user, password) {
        const s = await this.db.json("POST", "/v1/auth/setup", { user, password });
        this.db.setToken(s.token);
        return s;
    }
    async login(user, password) {
        const s = await this.db.json("POST", "/v1/auth/login", { user, password });
        this.db.setToken(s.token);
        return s;
    }
    async logout() {
        try {
            await this.db.json("POST", "/v1/auth/logout", {});
        }
        finally {
            this.db.setToken(undefined);
        }
    }
    me() {
        return this.db.json("GET", "/v1/auth/me");
    }
    async users() {
        return (await this.db.json("GET", "/v1/auth/users")).users;
    }
    createUser(user, password, roles) {
        return this.db.json("POST", "/v1/auth/users", { user, password, roles });
    }
    updateUser(name, patch) {
        return this.db.json("PUT", `/v1/auth/users/${encodeURIComponent(name)}`, patch);
    }
    deleteUser(name) {
        return this.db.json("DELETE", `/v1/auth/users/${encodeURIComponent(name)}`);
    }
}
export class Collection {
    constructor(db, name) {
        this.db = db;
        this.name = name;
    }
    async insert(docs) {
        return this.db.execute({ insert: this.name, docs: Array.isArray(docs) ? docs : [docs] });
    }
    async find(filter = {}, opts = {}) {
        const req = { find: this.name, filter };
        if (opts.project)
            req.project = opts.project;
        if (opts.sort)
            req.sort = opts.sort;
        if (opts.limit !== undefined)
            req.limit = opts.limit;
        if (opts.skip !== undefined)
            req.skip = opts.skip;
        if (opts.asOf)
            req.asOf = opts.asOf;
        const r = await this.db.execute(req);
        return r.docs;
    }
    async findOne(filter = {}, opts = {}) {
        const docs = await this.find(filter, { ...opts, limit: 1 });
        return docs[0] ?? null;
    }
    async get(id) {
        return this.findOne({ _id: id });
    }
    async update(filter, update, opts = {}) {
        // The `update` key carries the collection name, so the update document travels as `patch`.
        return this.db.execute({ update: this.name, filter, patch: update, upsert: !!opts.upsert, multi: opts.multi ?? true, returnDocs: !!opts.returnDocs });
    }
    async updateOne(filter, update, opts = {}) {
        return this.update(filter, update, { ...opts, multi: false });
    }
    async replace(id, doc) {
        return this.db.execute({ replace: this.name, id, doc });
    }
    async delete(filter, multi = true) {
        return this.db.execute({ delete: this.name, filter, multi });
    }
    async count(filter = {}) {
        return (await this.db.execute({ count: this.name, filter })).count;
    }
    async aggregate(pipeline, vars) {
        const req = { aggregate: this.name, pipeline };
        if (vars)
            req.let = vars;
        return (await this.db.execute(req)).docs;
    }
    async history(id, limit = 50) {
        return (await this.db.execute({ history: this.name, id, limit })).versions;
    }
    async shapes() {
        return this.db.execute({ shapes: this.name });
    }
    async createIndex(index) {
        return this.db.execute({ createIndex: this.name, index });
    }
}
export class KvApi {
    constructor(db) {
        this.db = db;
    }
    async get(coll, key) {
        const r = await this.db.execute({ get: coll, key });
        return r.value;
    }
    async put(coll, key, value, ttl) {
        const req = { put: coll, key, value };
        if (ttl)
            req.ttl = ttl;
        await this.db.execute(req);
    }
    async del(coll, key) {
        const r = await this.db.execute({ del: coll, key });
        return !!r.deleted;
    }
    async scan(coll, opts = {}) {
        const r = await this.db.execute({ scan: coll, ...opts });
        return r.items;
    }
}
export class BlobApi {
    constructor(db) {
        this.db = db;
    }
    /** Upload bytes; returns the `{"$blob": {hash, len}}` reference to store in documents. */
    async put(data) {
        const body = data instanceof Blob ? data : data instanceof Uint8Array ? new Blob([data]) : new Blob([data]);
        const r = await this.db.raw("POST", "/v1/blobs", body, { "Content-Type": "application/octet-stream" });
        return (await r.json());
    }
    async get(hash) {
        const r = await this.db.raw("GET", `/v1/blobs/${hash}`);
        return await r.blob();
    }
}
/**
 * Hybrid logical clock identical to the server's: high 52 bits wall-clock
 * microseconds, low 12 bits a logical counter. Values exceed 2^53
 * (~1.8e15 << 12 ≈ 7.4e18), so we keep them as BigInt internally and
 * expose JS numbers only where the wire needs them.
 */
class Hlc {
    constructor(floor) {
        this.last = 0n;
        if (floor)
            this.last = floor;
    }
    now() {
        const phys = BigInt(Math.floor(Date.now() * 1000)) << 12n;
        this.last = phys > this.last ? phys : this.last + 1n;
        return this.last;
    }
    observe(remote) {
        if (remote > this.last)
            this.last = remote;
    }
}
/** Wire `hlc` numbers may exceed 2^53; the server emits them as integers.
 *  We parse JSON with a reviver-free approach and so accept precision loss
 *  only for display; comparisons use BigInt built from the string form
 *  when available. To stay exact we transport hlc as a string when it is
 *  too large for a double. The server accepts both. */
function hlcToWire(h) {
    return h <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(h) : h.toString();
}
function hlcFromWire(v) {
    return typeof v === "string" ? BigInt(v) : BigInt(Math.trunc(v));
}
function stampCmp(a, b) {
    const ha = hlcFromWire(a.hlc), hb = hlcFromWire(b.hlc);
    if (ha !== hb)
        return ha < hb ? -1 : 1;
    return a.actor < b.actor ? -1 : a.actor > b.actor ? 1 : 0;
}
const EMPTY_STAMP = { hlc: 0, actor: "" };
function elemKey(v) {
    return JSON.stringify(v);
}
function splitPath(p) {
    return p.split(".");
}
function getPath(root, path) {
    let cur = root;
    for (const seg of splitPath(path)) {
        if (cur === null || typeof cur !== "object")
            return undefined;
        cur = Array.isArray(cur) ? cur[Number(seg)] : cur[seg];
    }
    return cur;
}
function setPath(root, path, value) {
    const segs = splitPath(path);
    let cur = root;
    for (let i = 0; i < segs.length - 1; i++) {
        const s = segs[i];
        if (cur[s] === null || typeof cur[s] !== "object")
            cur[s] = {};
        cur = cur[s];
    }
    cur[segs[segs.length - 1]] = value;
}
function removePath(root, path) {
    const segs = splitPath(path);
    let cur = root;
    for (let i = 0; i < segs.length - 1; i++) {
        cur = cur?.[segs[i]];
        if (cur === null || typeof cur !== "object")
            return;
    }
    if (cur && typeof cur === "object")
        delete cur[segs[segs.length - 1]];
}
function newMeta() {
    return { fields: {}, counters: {}, sets: {}, deleted: null };
}
function maxFieldHlc(m) {
    let best = 0n;
    for (const s of Object.values(m.fields)) {
        const h = hlcFromWire(s.hlc);
        if (h > best)
            best = h;
    }
    return best;
}
export function isDeleted(m) {
    return m.deleted !== null && hlcFromWire(m.deleted) >= maxFieldHlc(m);
}
function ancestorStamp(m, path) {
    let best = null;
    let cur = path;
    let i;
    while ((i = cur.lastIndexOf(".")) >= 0) {
        cur = cur.slice(0, i);
        const s = m.fields[cur];
        if (s && (!best || stampCmp(s, best) > 0))
            best = s;
    }
    return best;
}
function clearDescendants(m, path, below) {
    const prefix = path + ".";
    for (const k of Object.keys(m.fields))
        if (k.startsWith(prefix) && stampCmp(m.fields[k], below) < 0)
            delete m.fields[k];
    for (const k of Object.keys(m.counters))
        if (k.startsWith(prefix) || k === path)
            delete m.counters[k];
    for (const k of Object.keys(m.sets))
        if (k.startsWith(prefix) || k === path)
            delete m.sets[k];
}
function setField(doc, m, path, value, stamp) {
    const existing = m.fields[path] ?? EMPTY_STAMP;
    const anc = ancestorStamp(m, path) ?? EMPTY_STAMP;
    if (stampCmp(stamp, existing) <= 0 || stampCmp(stamp, anc) <= 0)
        return false;
    if (value === undefined)
        removePath(doc, path);
    else
        setPath(doc, path, value);
    m.fields[path] = stamp;
    clearDescendants(m, path, stamp);
    return true;
}
/** Apply one operation to (doc, meta). Mirrors `crdt::apply`. */
export function applyOp(doc, m, op) {
    var _a, _b;
    const stamp = { hlc: op.hlc, actor: op.actor };
    const h = hlcFromWire(op.hlc);
    if (m.deleted !== null && h > hlcFromWire(m.deleted) && op.op !== "delete") {
        const d = hlcFromWire(m.deleted);
        for (const [k, s] of Object.entries(m.fields)) {
            if (hlcFromWire(s.hlc) <= d) {
                removePath(doc, k);
                delete m.fields[k];
                delete m.counters[k];
                delete m.sets[k];
            }
        }
        m.deleted = null;
    }
    switch (op.op) {
        case "set":
            return setField(doc, m, op.path, op.value, stamp);
        case "unset":
            return setField(doc, m, op.path, undefined, stamp);
        case "insert": {
            let any = false;
            for (const [k, v] of Object.entries((op.value ?? {}))) {
                if (k === "_id")
                    continue;
                any = setField(doc, m, k, v, stamp) || any;
            }
            return any;
        }
        case "inc": {
            const path = op.path;
            const resetAt = m.fields[path] ? hlcFromWire(m.fields[path].hlc) : 0n;
            if (h < resetAt)
                return false;
            const ctr = ((_a = m.counters)[path] ?? (_a[path] = {}));
            if (!("_base" in ctr)) {
                const cur = getPath(doc, path);
                ctr["_base"] = typeof cur === "number" ? cur : 0;
            }
            ctr[op.actor] = (ctr[op.actor] ?? 0) + Number(op.value ?? 0);
            const total = Object.values(ctr).reduce((a, b) => a + b, 0);
            setPath(doc, path, total);
            return true;
        }
        case "add":
        case "rem": {
            const path = op.path;
            const resetAt = m.fields[path] ? hlcFromWire(m.fields[path].hlc) : 0n;
            if (h < resetAt)
                return false;
            const adding = op.op === "add";
            const set = ((_b = m.sets)[path] ?? (_b[path] = {}));
            if (Object.keys(set).length === 0) {
                const cur = getPath(doc, path);
                if (Array.isArray(cur))
                    for (const e of cur)
                        set[elemKey(e)] = { added: Number(resetAt), removed: 0, elem: e };
            }
            const key = elemKey(op.value);
            const entry = (set[key] ?? (set[key] = { added: 0, removed: 0, elem: op.value }));
            const hn = Number(h);
            if (adding)
                entry.added = Math.max(entry.added, hn);
            else
                entry.removed = Math.max(entry.removed, hn);
            const present = Object.values(set)
                .filter((e) => e.added > e.removed || (e.added === e.removed && e.added > 0 && adding))
                .sort((a, b) => a.added - b.added)
                .map((e) => e.elem);
            setPath(doc, path, present);
            return true;
        }
        case "delete": {
            const was = isDeleted(m);
            const cur = m.deleted === null ? 0n : hlcFromWire(m.deleted);
            m.deleted = hlcToWire(h > cur ? h : cur);
            return isDeleted(m) !== was;
        }
    }
    return false;
}
function randomActor() {
    const b = new Uint8Array(16);
    if (typeof crypto !== "undefined" && crypto.getRandomValues)
        crypto.getRandomValues(b);
    else
        for (let i = 0; i < 16; i++)
            b[i] = Math.floor(Math.random() * 256);
    return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
}
function uuidv7() {
    const b = new Uint8Array(16);
    if (typeof crypto !== "undefined" && crypto.getRandomValues)
        crypto.getRandomValues(b);
    else
        for (let i = 0; i < 16; i++)
            b[i] = Math.floor(Math.random() * 256);
    const ms = BigInt(Date.now());
    for (let i = 0; i < 6; i++)
        b[i] = Number((ms >> BigInt(8 * (5 - i))) & 0xffn);
    b[6] = (b[6] & 0x0f) | 0x70;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}
/** Minimal filter matching for offline `find` (equality and a few operators). */
function matchFilter(doc, filter) {
    return localMatches(filter, doc);
}
function eq(v, t) {
    if (Array.isArray(v) && !Array.isArray(t))
        return v.some((e) => eq(e, t));
    if (v === undefined)
        return t === null;
    return JSON.stringify(v) === JSON.stringify(t);
}
/**
 * Offline-first store for mergeable collections.
 *
 *   const store = new OfflineStore({ storage: localStorage });
 *   store.collection("todos").insert({ _id: "t1", title: "Buy milk", done: false });
 *   store.collection("todos").update({ _id: "t1" }, { $set: { done: true } });
 *   await store.sync(new Mmdb({ url: "http://localhost:7777" }));   // when online
 */
export class OfflineStore {
    constructor(opts = {}) {
        this.seq = 0;
        this.data = {};
        this.clock = {};
        this.outbox = [];
        this.listeners = new Set();
        this.db = opts.db ?? "default";
        this.storage = opts.storage;
        this.key = opts.key ?? "mmdb-offline";
        const saved = this.load();
        this.actor = opts.actor ?? saved?.actor ?? randomActor();
        this.hlc = new Hlc(saved ? hlcFromWire(saved.hlc) : undefined);
        if (saved) {
            this.data = saved.data;
            this.clock = saved.clock;
            this.outbox = saved.outbox;
            this.seq = saved.seq;
        }
        this.persist();
    }
    onChange(cb) {
        this.listeners.add(cb);
        return () => this.listeners.delete(cb);
    }
    /** Collections are keyed by their full `database.collection` name, the
     *  same name the server uses in its operation log, so pulled operations
     *  land in the same bucket a local `collection("todos")` writes to. */
    qualify(name) {
        return name.includes(".") ? name : `${this.db}.${name}`;
    }
    collection(name) {
        return new OfflineCollection(this, this.qualify(name));
    }
    /** Pending operations not yet acknowledged by a server. */
    pending() {
        return this.outbox.length;
    }
    getClock() {
        return { ...this.clock };
    }
    // ---- internal application (local and remote share one path)
    bucket(coll) {
        var _a;
        return ((_a = this.data)[coll] ?? (_a[coll] = {}));
    }
    idKey(id) {
        return JSON.stringify(id);
    }
    applyLocal(coll, id, kind, path, value) {
        const h = this.hlc.now();
        const op = { hlc: hlcToWire(h), actor: this.actor, seq: this.seq++, coll, id, op: kind };
        if (path !== undefined)
            op.path = path;
        if (value !== undefined)
            op.value = value;
        this.applyOp(op);
        this.outbox.push(op);
        this.clock[this.actor] = op.hlc;
        this.persist();
        this.emit(coll);
    }
    /** Apply an op from anywhere; idempotent against the vector clock. */
    applyOp(op) {
        const b = this.bucket(op.coll);
        const k = this.idKey(op.id);
        const st = (b[k] ?? (b[k] = { doc: {}, meta: newMeta() }));
        const changed = applyOp(st.doc, st.meta, op);
        if (!("_id" in st.doc))
            st.doc._id = op.id;
        return changed;
    }
    applyRemote(ops) {
        let n = 0;
        const touched = new Set();
        // Ops of one commit share an hlc (and differ by seq), so decide what is
        // new against the clock as it was before this batch, not op by op.
        const before = {};
        for (const [actor, h] of Object.entries(this.clock))
            before[actor] = hlcFromWire(h);
        for (const op of ops) {
            const h = hlcFromWire(op.hlc);
            if (op.actor === this.actor || h <= (before[op.actor] ?? 0n))
                continue;
            this.hlc.observe(h);
            this.applyOp(op);
            const cur = this.clock[op.actor];
            if (cur === undefined || h > hlcFromWire(cur))
                this.clock[op.actor] = op.hlc;
            touched.add(op.coll);
            n++;
        }
        if (n)
            this.persist();
        for (const c of touched)
            this.emit(c);
        return n;
    }
    read(coll, id) {
        const st = this.bucket(coll)[this.idKey(id)];
        if (!st || isDeleted(st.meta))
            return null;
        return structuredClone(st.doc);
    }
    readAll(coll) {
        return Object.values(this.bucket(coll)).filter((s) => !isDeleted(s.meta)).map((s) => structuredClone(s.doc));
    }
    /**
     * Two-way sync with a server. Pushes the outbox, then pulls everything
     * newer than our clock. Safe to call repeatedly and after failures: the
     * outbox is only cleared once the server acknowledged it.
     */
    async sync(client, collections, batch = 500) {
        let pushed = 0;
        while (this.outbox.length) {
            const chunk = this.outbox.slice(0, batch);
            await client.syncPush(chunk);
            this.outbox.splice(0, chunk.length);
            pushed += chunk.length;
            this.persist();
        }
        let pulled = 0;
        for (;;) {
            const r = await client.syncPull(this.clock, collections, batch);
            if (!r.ops.length)
                break;
            pulled += this.applyRemote(r.ops);
            // advance the clock even for ops we skipped so paging terminates
            for (const op of r.ops) {
                const cur = this.clock[op.actor] ?? 0;
                if (hlcFromWire(op.hlc) > hlcFromWire(cur))
                    this.clock[op.actor] = op.hlc;
            }
            this.persist();
            if (r.ops.length < batch)
                break;
        }
        return { pushed, pulled };
    }
    /** Keep syncing on an interval while online. Returns a stop function. */
    autoSync(client, everyMs = 5000, collections, onError) {
        let stopped = false;
        const tick = async () => {
            if (stopped)
                return;
            try {
                if (typeof navigator === "undefined" || navigator.onLine !== false)
                    await this.sync(client, collections);
            }
            catch (e) {
                onError?.(e);
            }
            if (!stopped)
                setTimeout(tick, everyMs);
        };
        tick();
        return () => {
            stopped = true;
        };
    }
    emit(coll) {
        for (const l of this.listeners)
            l(coll);
    }
    persist() {
        if (!this.storage)
            return;
        this.storage.setItem(this.key, JSON.stringify({ actor: this.actor, hlc: hlcToWire(this.hlc.now()), seq: this.seq, data: this.data, clock: this.clock, outbox: this.outbox }));
    }
    load() {
        if (!this.storage)
            return null;
        const s = this.storage.getItem(this.key);
        if (!s)
            return null;
        try {
            return JSON.parse(s);
        }
        catch {
            return null;
        }
    }
    /** Forget everything locally (server data is untouched). */
    reset() {
        this.data = {};
        this.clock = {};
        this.outbox = [];
        this.storage?.removeItem(this.key);
    }
}
export class OfflineCollection {
    constructor(store, name) {
        this.store = store;
        this.name = name;
    }
    insert(doc) {
        const id = doc._id ?? uuidv7();
        const { _id, ...rest } = doc;
        this.store.applyLocal(this.name, id, "insert", undefined, rest);
        return id;
    }
    get(id) {
        return this.store.read(this.name, id);
    }
    /** Query local documents with the same filter language as the server. */
    find(filter = {}, opts = {}) {
        const docs = this.store.readAll(this.name).filter((d) => localMatches(filter, d));
        return applyFindOptions(docs, opts);
    }
    findOne(filter = {}, opts = {}) {
        return this.find(filter, { ...opts, limit: 1 })[0] ?? null;
    }
    count(filter = {}) {
        return this.find(filter).length;
    }
    /** Run an aggregation pipeline locally ($match, $group, $sort, $unwind, $knn, $window.$timeBucket, ...). */
    aggregate(pipeline, vars = {}) {
        return localAggregate(this.store.readAll(this.name), pipeline, vars);
    }
    /** Update operators: $set, $unset, $inc, $addToSet, $pull (value), $push (LWW of the resulting array). */
    update(filter, update) {
        const docs = this.find(filter);
        for (const d of docs)
            this.applyUpdate(d._id, d, update);
        return docs.length;
    }
    applyUpdate(id, current, update) {
        for (const [op, fields] of Object.entries(update)) {
            for (const [path, v] of Object.entries(fields)) {
                if (path === "_id")
                    continue;
                switch (op) {
                    case "$set":
                        this.store.applyLocal(this.name, id, "set", path, v);
                        break;
                    case "$unset":
                        this.store.applyLocal(this.name, id, "unset", path);
                        break;
                    case "$inc":
                        this.store.applyLocal(this.name, id, "inc", path, v);
                        break;
                    case "$addToSet":
                        for (const e of Array.isArray(v?.$each) ? v.$each : [v])
                            this.store.applyLocal(this.name, id, "add", path, e);
                        break;
                    case "$pull":
                        this.store.applyLocal(this.name, id, "rem", path, v);
                        break;
                    case "$push": {
                        const arr = Array.isArray(getPath(current, path)) ? [...getPath(current, path)] : [];
                        arr.push(...(Array.isArray(v?.$each) ? v.$each : [v]));
                        this.store.applyLocal(this.name, id, "set", path, arr);
                        break;
                    }
                    default:
                        throw new Error(`OfflineStore: unsupported update operator ${op}`);
                }
            }
        }
    }
    delete(filter) {
        const docs = this.find(filter);
        for (const d of docs)
            this.store.applyLocal(this.name, d._id, "delete");
        return docs.length;
    }
}
