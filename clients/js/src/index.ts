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

import { matches as localMatches, applyFindOptions, aggregate as localAggregate, type LocalFindOptions } from "./query.ts";
export { matches, aggregate as runPipeline, evalExpr, compare } from "./query.ts";
export type { LocalFindOptions } from "./query.ts";

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };
export type Doc = { [k: string]: Json };

export interface MmdbOptions {
  url: string;
  token?: string;
  /** Database that unqualified collection names belong to (sent as `db` on every request). */
  db?: string;
  fetch?: typeof fetch;
}

export interface AuthUser {
  name: string;
  roles: string[];
  createdAt?: string;
}
export interface AuthStatus {
  setupRequired: boolean;
  authRequired: boolean;
  user: AuthUser | null;
  version?: string;
}
export interface AuthSession {
  token: string;
  user: AuthUser;
  expires?: string;
}

export class MmdbError extends Error {
  constructor(public status: number, public code: string, message: string) {
    super(message);
    this.name = "MmdbError";
  }
}

// ------------------------------------------------------------ REST client

export class Mmdb {
  private url: string;
  private token?: string;
  private database?: string;
  private f: typeof fetch;
  readonly kv: KvApi;
  readonly blobs: BlobApi;
  readonly auth: AuthApi;
  /** Agent memory: remember, recall (hybrid vector + text + recency), forget. */
  readonly memory: MemoryApi;
  readonly ai: AiAdminApi;

  constructor(opts: MmdbOptions) {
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
  setToken(token?: string): void {
    this.token = token || undefined;
  }
  getToken(): string | undefined {
    return this.token;
  }
  /** Select the database for unqualified collection names. */
  setDb(db?: string): void {
    this.database = db || undefined;
  }
  getDb(): string | undefined {
    return this.database;
  }
  baseUrl(): string {
    return this.url;
  }

  headers(extra: Record<string, string> = {}): Record<string, string> {
    const h: Record<string, string> = { ...extra };
    if (this.token) h["Authorization"] = `Bearer ${this.token}`;
    return h;
  }

  async raw(method: string, path: string, body?: BodyInit | null, headers: Record<string, string> = {}): Promise<Response> {
    const r = await this.f(`${this.url}${path}`, { method, body: body ?? undefined, headers: this.headers(headers) });
    if (!r.ok) {
      let code = "error";
      let message = r.statusText;
      try {
        const j = (await r.json()) as any;
        code = j?.error?.code ?? code;
        message = j?.error?.message ?? message;
      } catch {
        /* non-JSON error body */
      }
      throw new MmdbError(r.status, code, message);
    }
    return r;
  }

  async json<T = any>(method: string, path: string, body?: Json): Promise<T> {
    const r = await this.raw(method, path, body === undefined ? null : JSON.stringify(body), body === undefined ? {} : { "Content-Type": "application/json" });
    return (await r.json()) as T;
  }

  /** Execute any request document (adds `db` when one is selected and the request has none). */
  execute<T = any>(req: Doc): Promise<T> {
    const body = this.database && req.db === undefined ? { ...req, db: this.database } : req;
    return this.json<T>("POST", "/v1/db", body);
  }

  collection(name: string): Collection {
    return new Collection(this, name);
  }

  ping(): Promise<{ ok: boolean; version?: string }> {
    return this.execute({ ping: true });
  }

  stats(): Promise<Doc> {
    return this.json("GET", "/v1/stats");
  }

  /**
   * Ask a question in natural language. The server's AI provider inspects the
   * collections of the current database, runs request documents (read-only
   * unless `readonly: false`) and answers. Every request it ran comes back
   * in `steps`. Fails with `unsupported` when no AI provider is configured.
   */
  ask(question: string, opts: AskOptions = {}): Promise<AskResult> {
    const req: Doc = { ask: question };
    if (opts.collections) req.collections = opts.collections;
    if (opts.maxSteps !== undefined) req.maxSteps = opts.maxSteps;
    if (opts.readonly !== undefined) req.readonly = opts.readonly;
    if (opts.asOf !== undefined) req.asOf = opts.asOf;
    if (opts.db !== undefined) req.db = opts.db;
    if (opts.provider !== undefined) req.provider = opts.provider;
    if (opts.model !== undefined) req.model = opts.model;
    return this.execute<AskResult>(req);
  }

  /** Replication state of this node: `{mode: "standalone"|"raft", readOnly, leader, raft}`. */
  cluster(): Promise<ClusterStatus> {
    return this.json("GET", "/v1/cluster/status");
  }

  /** Sharding topology when this address is a router (404 on a plain server). */
  routerTopology(): Promise<RouterTopology> {
    return this.json("GET", "/v1/router/topology");
  }

  /** Embed texts with the server's embedding provider. */
  embed(texts: string[]): Promise<{ vectors: number[][]; dims: number; provider: string }> {
    return this.execute({ embed: texts });
  }

  /** The Model Context Protocol endpoint agents connect to. */
  mcpUrl(): string {
    return `${this.url}/mcp`;
  }

  /** Send one JSON-RPC request to the MCP endpoint (e.g. `tools/list`). */
  async mcp<T = any>(method: string, params: Doc = {}): Promise<T> {
    const body = await this.json<{ result?: T; error?: { code: number; message: string } }>("POST", "/mcp", { jsonrpc: "2.0", id: Date.now(), method, params });
    if (body && body.error) throw new MmdbError(400, "mcp_error", body.error.message);
    return (body && body.result) as T;
  }

  /** Server-sent change stream. Returns a stop function. */
  changes(since: number | string | null, cb: (change: Doc) => void, collection?: string, onError?: (e: unknown) => void): () => void {
    const q = new URLSearchParams();
    if (since !== null && since !== undefined) q.set("since", String(since));
    if (collection) q.set("collection", collection);
    return this.sse(`/v1/changes?${q}`, "GET", undefined, (ev, data) => {
      if (ev === "change") cb(data as Doc);
    }, onError);
  }

  /** Subscribe to a live pipeline: `snapshot` once, then `delta`s. */
  live(name: string, request: Doc, cb: (event: "snapshot" | "delta", data: Doc) => void, onError?: (e: unknown) => void): () => void {
    return this.sse(`/v1/live/${encodeURIComponent(name)}`, "POST", request, (ev, data) => {
      if (ev === "snapshot" || ev === "delta") cb(ev, data as Doc);
    }, onError);
  }

  /** Minimal SSE reader over fetch (works for POST too). */
  private sse(path: string, method: string, body: Doc | undefined, on: (event: string, data: Json) => void, onError?: (e: unknown) => void): () => void {
    const ctrl = new AbortController();
    (async () => {
      try {
        const r = await this.f(`${this.url}${path}`, {
          method,
          body: body ? JSON.stringify(body) : undefined,
          headers: this.headers(body ? { "Content-Type": "application/json", "Accept": "text/event-stream" } : { "Accept": "text/event-stream" }),
          signal: ctrl.signal,
        });
        if (!r.ok || !r.body) throw new MmdbError(r.status, "sse", r.statusText);
        const reader = r.body.getReader();
        const dec = new TextDecoder();
        let buf = "";
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          buf += dec.decode(value, { stream: true });
          let idx: number;
          while ((idx = buf.indexOf("\n\n")) >= 0) {
            const chunk = buf.slice(0, idx);
            buf = buf.slice(idx + 2);
            let event = "message";
            const dataLines: string[] = [];
            for (const line of chunk.split("\n")) {
              if (line.startsWith("event:")) event = line.slice(6).trim();
              else if (line.startsWith("data:")) dataLines.push(line.slice(5).trimStart());
            }
            if (dataLines.length) {
              try {
                on(event, JSON.parse(dataLines.join("\n")));
              } catch (e) {
                onError?.(e);
              }
            }
          }
        }
      } catch (e) {
        if (!ctrl.signal.aborted) onError?.(e);
      }
    })();
    return () => ctrl.abort();
  }

  // ---- sync endpoints (used by OfflineStore, usable directly)
  syncClock(): Promise<Clock> {
    return this.json<{ clock: Clock }>("GET", "/v1/sync/clock").then((r) => r.clock ?? (r as unknown as Clock));
  }
  async syncPull(since: Clock, collections?: string[], limit = 500, filter?: Doc): Promise<{ ops: WireOp[]; clock: Clock }> {
    const body: Doc = { since: since as Doc, limit };
    if (collections) body.collections = collections;
    if (filter) body.filter = filter;
    const r = await this.raw("POST", "/v1/sync/pull", JSON.stringify(body), { "Content-Type": "application/json" });
    // HLC values exceed 2^53: quote them before JSON.parse so no precision is lost.
    const text = (await r.text()).replace(/"hlc":\s*(-?\d{16,})/g, '"hlc":"$1"');
    return JSON.parse(text);
  }
  syncPush(ops: WireOp[]): Promise<{ applied: number; clock: Clock }> {
    return this.json("POST", "/v1/sync/push", { ops: ops as unknown as Json });
  }
}

/** Users, sessions and first-run setup (`/v1/auth/*`). */
export interface AskOptions {
  /** Restrict the model to these collections (short or full names). */
  collections?: string[];
  /** Maximum request documents the model may run (server default 6). */
  maxSteps?: number;
  /** Default true: the model may only read. */
  readonly?: boolean;
  /** Answer from the data as it was at this instant. */
  asOf?: string;
  db?: string;
  /** Which configured language-model provider answers (default: the server's default). */
  provider?: string;
  /** Override the provider's model for this question. */
  model?: string;
}
export interface AskStep { request: Doc; result: Json; elapsedMs: number }
export interface AskResult { answer: string; steps: AskStep[]; model: string; usage: Doc }

export interface AskProvider { id: string; kind: string; model: string | null; url: string | null; default: boolean; hasKey?: boolean }
export interface AiProviders { active: AskProvider[]; default: string | null; stored: AskProvider[]; presets: { id: string; kind: string; url: string | null; model: string; keyEnv: string | null }[]; configPath: string; anthropicSignedIn: boolean }
export interface AiProviderInput { kind?: "openai" | "anthropic"; url?: string; apiKey?: string; model?: string; default?: boolean; test?: boolean }
export interface AiSummary { ask: string | null; askError: string | null; providers: string[]; embed: string; dims: number }
export interface AiProviderResult { ok: boolean; id?: string; summary: AiSummary; test?: { ok: boolean; model?: string; answer?: string; error?: string }; removed?: boolean }

/** Administration of language-model providers for `ask` (admin role). */
export class AiAdminApi {
  constructor(private db: Mmdb) {}
  providers(): Promise<AiProviders> {
    return this.db.json("GET", "/v1/ai/providers");
  }
  setProvider(id: string, input: AiProviderInput): Promise<AiProviderResult> {
    return this.db.json("PUT", `/v1/ai/providers/${encodeURIComponent(id)}`, input as Doc);
  }
  removeProvider(id: string): Promise<AiProviderResult> {
    return this.db.json("DELETE", `/v1/ai/providers/${encodeURIComponent(id)}`);
  }
  setDefault(id: string): Promise<AiProviderResult> {
    return this.db.json("POST", "/v1/ai/providers/default", { id });
  }
}

export interface RaftStatus { node: number; role: string; term: number; leader: number | null; lastIndex: number; commitIndex: number; appliedIndex: number; matchIndex: { [peer: string]: number }; pending: number; firstIndex: number; snapshotIndex: number; snapshotTerm: number; durableAppliedIndex: number; logBytes: number; keepTail: number; listen?: string; peers?: { id: number; addr: string }[] }
export interface ClusterStatus { mode: "standalone" | "raft"; readOnly: boolean; leader: { id: number; addr: string } | null; raft: RaftStatus | null }
export interface RouterTopology { shards: { index: number; url: string; healthy: boolean; stats?: Doc | null }[]; placement: string }
export interface Memory { _id: Json; text: string; metadata?: Doc; createdAt?: Json; score?: number; [k: string]: Json | undefined }

/** Agent memory primitives stored in the `memories` collection of the current database. */
export class MemoryApi {
  constructor(private db: Mmdb) {}
  /** Store a memory; returns its id. The server embeds it when an embedding provider exists. */
  async remember(text: string, metadata?: Doc, id?: Json): Promise<Json> {
    const body: Doc = { text };
    if (metadata) body.metadata = metadata;
    if (id !== undefined && id !== null) body.id = id;
    const r = await this.db.execute<{ id: Json }>({ remember: body });
    return r.id;
  }
  /** Hybrid recall: vector similarity (when embeddings exist) plus text relevance, fused with recency. */
  async recall(query: string, opts: { k?: number; filter?: Doc; recency?: string } = {}): Promise<Memory[]> {
    const body: Doc = { query };
    if (opts.k !== undefined) body.k = opts.k;
    if (opts.filter) body.filter = opts.filter;
    if (opts.recency) body.recency = opts.recency;
    const r = await this.db.execute<{ memories: Memory[] }>({ recall: body });
    return r.memories || [];
  }
  /** Forget one memory by id, or every memory matching a filter. */
  async forget(idOrFilter: Json | { filter: Doc }): Promise<{ forgotten: number }> {
    const body: Doc = idOrFilter !== null && typeof idOrFilter === "object" && !Array.isArray(idOrFilter) && "filter" in (idOrFilter as Doc) ? { filter: (idOrFilter as { filter: Doc }).filter } : { id: idOrFilter as Json };
    return this.db.execute({ forget: body });
  }
}

export class AuthApi {
  constructor(private db: Mmdb) {}
  status(): Promise<AuthStatus> {
    return this.db.json("GET", "/v1/auth/status");
  }
  /** Create the first administrator; only allowed while no users exist. */
  async setup(user: string, password: string): Promise<AuthSession> {
    const s = await this.db.json<AuthSession>("POST", "/v1/auth/setup", { user, password });
    this.db.setToken(s.token);
    return s;
  }
  async login(user: string, password: string): Promise<AuthSession> {
    const s = await this.db.json<AuthSession>("POST", "/v1/auth/login", { user, password });
    this.db.setToken(s.token);
    return s;
  }
  async logout(): Promise<void> {
    try {
      await this.db.json("POST", "/v1/auth/logout", {});
    } finally {
      this.db.setToken(undefined);
    }
  }
  me(): Promise<{ user: AuthUser }> {
    return this.db.json("GET", "/v1/auth/me");
  }
  async users(): Promise<AuthUser[]> {
    return (await this.db.json<{ users: AuthUser[] }>("GET", "/v1/auth/users")).users;
  }
  createUser(user: string, password: string, roles: string[]): Promise<{ user: AuthUser }> {
    return this.db.json("POST", "/v1/auth/users", { user, password, roles });
  }
  updateUser(name: string, patch: { password?: string; roles?: string[] }): Promise<{ user: AuthUser }> {
    return this.db.json("PUT", `/v1/auth/users/${encodeURIComponent(name)}`, patch as Doc);
  }
  deleteUser(name: string): Promise<{ ok: boolean }> {
    return this.db.json("DELETE", `/v1/auth/users/${encodeURIComponent(name)}`);
  }
}

export interface FindOptions {
  project?: Doc;
  sort?: Doc;
  limit?: number;
  skip?: number;
  asOf?: string;
}

export class Collection {
  constructor(private db: Mmdb, readonly name: string) {}

  async insert(docs: Doc | Doc[]): Promise<{ inserted: number; ids: Json[] }> {
    return this.db.execute({ insert: this.name, docs: Array.isArray(docs) ? docs : [docs] });
  }
  async find(filter: Doc = {}, opts: FindOptions = {}): Promise<Doc[]> {
    const req: Doc = { find: this.name, filter };
    if (opts.project) req.project = opts.project;
    if (opts.sort) req.sort = opts.sort;
    if (opts.limit !== undefined) req.limit = opts.limit;
    if (opts.skip !== undefined) req.skip = opts.skip;
    if (opts.asOf) req.asOf = opts.asOf;
    const r = await this.db.execute<{ docs: Doc[] }>(req);
    return r.docs;
  }
  async findOne(filter: Doc = {}, opts: FindOptions = {}): Promise<Doc | null> {
    const docs = await this.find(filter, { ...opts, limit: 1 });
    return docs[0] ?? null;
  }
  async get(id: Json): Promise<Doc | null> {
    return this.findOne({ _id: id });
  }
  async update(filter: Doc, update: Doc, opts: { upsert?: boolean; multi?: boolean; returnDocs?: boolean } = {}): Promise<{ matched: number; modified: number; upsertedId?: Json; docs?: Doc[] }> {
    // The `update` key carries the collection name, so the update document travels as `patch`.
    return this.db.execute({ update: this.name, filter, patch: update, upsert: !!opts.upsert, multi: opts.multi ?? true, returnDocs: !!opts.returnDocs });
  }
  async updateOne(filter: Doc, update: Doc, opts: { upsert?: boolean } = {}) {
    return this.update(filter, update, { ...opts, multi: false });
  }
  async replace(id: Json, doc: Doc): Promise<Doc> {
    return this.db.execute({ replace: this.name, id, doc });
  }
  async delete(filter: Doc, multi = true): Promise<{ deleted: number }> {
    return this.db.execute({ delete: this.name, filter, multi });
  }
  async count(filter: Doc = {}): Promise<number> {
    return (await this.db.execute<{ count: number }>({ count: this.name, filter })).count;
  }
  async aggregate(pipeline: Doc[], vars?: Doc): Promise<Doc[]> {
    const req: Doc = { aggregate: this.name, pipeline };
    if (vars) req.let = vars;
    return (await this.db.execute<{ docs: Doc[] }>(req)).docs;
  }
  async history(id: Json, limit = 50): Promise<Doc[]> {
    return (await this.db.execute<{ versions: Doc[] }>({ history: this.name, id, limit })).versions;
  }
  async shapes(): Promise<Doc> {
    return this.db.execute({ shapes: this.name });
  }
  async createIndex(index: Doc): Promise<Doc> {
    return this.db.execute({ createIndex: this.name, index });
  }
}

export class KvApi {
  constructor(private db: Mmdb) {}
  async get(coll: string, key: string): Promise<Json> {
    const r = await this.db.execute<{ value: Json }>({ get: coll, key });
    return r.value;
  }
  async put(coll: string, key: string, value: Json, ttl?: string): Promise<void> {
    const req: Doc = { put: coll, key, value };
    if (ttl) req.ttl = ttl;
    await this.db.execute(req);
  }
  async del(coll: string, key: string): Promise<boolean> {
    const r = await this.db.execute<{ deleted: number | boolean }>({ del: coll, key });
    return !!r.deleted;
  }
  async scan(coll: string, opts: { from?: string; to?: string; limit?: number; reverse?: boolean } = {}): Promise<{ key: Json; value: Json }[]> {
    const r = await this.db.execute<{ items: { key: Json; value: Json }[] }>({ scan: coll, ...opts } as Doc);
    return r.items;
  }
}

export class BlobApi {
  constructor(private db: Mmdb) {}
  /** Upload bytes; returns the `{"$blob": {hash, len}}` reference to store in documents. */
  async put(data: Blob | ArrayBuffer | Uint8Array): Promise<{ $blob: { hash: string; len: number } }> {
    const body: BodyInit = data instanceof Blob ? data : data instanceof Uint8Array ? new Blob([data as unknown as BlobPart]) : new Blob([data]);
    const r = await this.db.raw("POST", "/v1/blobs", body, { "Content-Type": "application/octet-stream" });
    return (await r.json()) as any;
  }
  async get(hash: string): Promise<Blob> {
    const r = await this.db.raw("GET", `/v1/blobs/${hash}`);
    return await r.blob();
  }
}

// ------------------------------------------------------------ CRDT / offline

export type Clock = { [actorHex: string]: number };

/** Wire format of a CRDT operation (matches `crdt::Op::to_value`). */
export interface WireOp {
  hlc: number;
  actor: string;
  seq: number;
  coll: string;
  id: Json;
  op: "set" | "unset" | "inc" | "add" | "rem" | "insert" | "delete";
  path?: string;
  value?: Json;
}

interface Stamp {
  hlc: number;
  actor: string;
}

interface SetEntry {
  added: number;
  removed: number;
  elem: Json;
}

interface Meta {
  fields: { [path: string]: Stamp };
  counters: { [path: string]: { [actor: string]: number } };
  sets: { [path: string]: { [key: string]: SetEntry } };
  deleted: number | null;
}

interface Stored {
  doc: Doc;
  meta: Meta;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface OfflineStoreOptions {
  /** 32 hex chars (16 bytes). Generated and persisted when absent. */
  actor?: string;
  /** localStorage-like persistence. Omit for memory only. */
  storage?: StorageLike;
  /** Key prefix in storage. */
  key?: string;
  /** Database that unqualified collection names belong to (default "default"). */
  db?: string;
}

/**
 * Hybrid logical clock identical to the server's: high 52 bits wall-clock
 * microseconds, low 12 bits a logical counter. Values exceed 2^53
 * (~1.8e15 << 12 ≈ 7.4e18), so we keep them as BigInt internally and
 * expose JS numbers only where the wire needs them.
 */
class Hlc {
  private last = 0n;
  constructor(floor?: bigint) {
    if (floor) this.last = floor;
  }
  now(): bigint {
    const phys = BigInt(Math.floor(Date.now() * 1000)) << 12n;
    this.last = phys > this.last ? phys : this.last + 1n;
    return this.last;
  }
  observe(remote: bigint) {
    if (remote > this.last) this.last = remote;
  }
}

/** Wire `hlc` numbers may exceed 2^53; the server emits them as integers.
 *  We parse JSON with a reviver-free approach and so accept precision loss
 *  only for display; comparisons use BigInt built from the string form
 *  when available. To stay exact we transport hlc as a string when it is
 *  too large for a double. The server accepts both. */
function hlcToWire(h: bigint): number | string {
  return h <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(h) : h.toString();
}
function hlcFromWire(v: number | string): bigint {
  return typeof v === "string" ? BigInt(v) : BigInt(Math.trunc(v));
}

function stampCmp(a: Stamp, b: Stamp): number {
  const ha = hlcFromWire(a.hlc as any), hb = hlcFromWire(b.hlc as any);
  if (ha !== hb) return ha < hb ? -1 : 1;
  return a.actor < b.actor ? -1 : a.actor > b.actor ? 1 : 0;
}

const EMPTY_STAMP: Stamp = { hlc: 0, actor: "" };

function elemKey(v: Json): string {
  return JSON.stringify(v);
}

function splitPath(p: string): string[] {
  return p.split(".");
}
function getPath(root: Json, path: string): Json | undefined {
  let cur: any = root;
  for (const seg of splitPath(path)) {
    if (cur === null || typeof cur !== "object") return undefined;
    cur = Array.isArray(cur) ? cur[Number(seg)] : cur[seg];
  }
  return cur;
}
function setPath(root: Doc, path: string, value: Json) {
  const segs = splitPath(path);
  let cur: any = root;
  for (let i = 0; i < segs.length - 1; i++) {
    const s = segs[i];
    if (cur[s] === null || typeof cur[s] !== "object") cur[s] = {};
    cur = cur[s];
  }
  cur[segs[segs.length - 1]] = value;
}
function removePath(root: Doc, path: string) {
  const segs = splitPath(path);
  let cur: any = root;
  for (let i = 0; i < segs.length - 1; i++) {
    cur = cur?.[segs[i]];
    if (cur === null || typeof cur !== "object") return;
  }
  if (cur && typeof cur === "object") delete cur[segs[segs.length - 1]];
}

function newMeta(): Meta {
  return { fields: {}, counters: {}, sets: {}, deleted: null };
}

function maxFieldHlc(m: Meta): bigint {
  let best = 0n;
  for (const s of Object.values(m.fields)) {
    const h = hlcFromWire(s.hlc as any);
    if (h > best) best = h;
  }
  return best;
}
export function isDeleted(m: Meta): boolean {
  return m.deleted !== null && hlcFromWire(m.deleted as any) >= maxFieldHlc(m);
}

function ancestorStamp(m: Meta, path: string): Stamp | null {
  let best: Stamp | null = null;
  let cur = path;
  let i: number;
  while ((i = cur.lastIndexOf(".")) >= 0) {
    cur = cur.slice(0, i);
    const s = m.fields[cur];
    if (s && (!best || stampCmp(s, best) > 0)) best = s;
  }
  return best;
}

function clearDescendants(m: Meta, path: string, below: Stamp) {
  const prefix = path + ".";
  for (const k of Object.keys(m.fields)) if (k.startsWith(prefix) && stampCmp(m.fields[k], below) < 0) delete m.fields[k];
  for (const k of Object.keys(m.counters)) if (k.startsWith(prefix) || k === path) delete m.counters[k];
  for (const k of Object.keys(m.sets)) if (k.startsWith(prefix) || k === path) delete m.sets[k];
}

function setField(doc: Doc, m: Meta, path: string, value: Json | undefined, stamp: Stamp): boolean {
  const existing = m.fields[path] ?? EMPTY_STAMP;
  const anc = ancestorStamp(m, path) ?? EMPTY_STAMP;
  if (stampCmp(stamp, existing) <= 0 || stampCmp(stamp, anc) <= 0) return false;
  if (value === undefined) removePath(doc, path);
  else setPath(doc, path, value);
  m.fields[path] = stamp;
  clearDescendants(m, path, stamp);
  return true;
}

/** Apply one operation to (doc, meta). Mirrors `crdt::apply`. */
export function applyOp(doc: Doc, m: Meta, op: WireOp): boolean {
  const stamp: Stamp = { hlc: op.hlc, actor: op.actor };
  const h = hlcFromWire(op.hlc as any);
  if (m.deleted !== null && h > hlcFromWire(m.deleted as any) && op.op !== "delete") {
    const d = hlcFromWire(m.deleted as any);
    for (const [k, s] of Object.entries(m.fields)) {
      if (hlcFromWire(s.hlc as any) <= d) {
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
      return setField(doc, m, op.path!, op.value, stamp);
    case "unset":
      return setField(doc, m, op.path!, undefined, stamp);
    case "insert": {
      let any = false;
      for (const [k, v] of Object.entries((op.value ?? {}) as Doc)) {
        if (k === "_id") continue;
        any = setField(doc, m, k, v, stamp) || any;
      }
      return any;
    }
    case "inc": {
      const path = op.path!;
      const resetAt = m.fields[path] ? hlcFromWire(m.fields[path].hlc as any) : 0n;
      if (h < resetAt) return false;
      const ctr = (m.counters[path] ??= {});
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
      const path = op.path!;
      const resetAt = m.fields[path] ? hlcFromWire(m.fields[path].hlc as any) : 0n;
      if (h < resetAt) return false;
      const adding = op.op === "add";
      const set = (m.sets[path] ??= {});
      if (Object.keys(set).length === 0) {
        const cur = getPath(doc, path);
        if (Array.isArray(cur)) for (const e of cur) set[elemKey(e)] = { added: Number(resetAt), removed: 0, elem: e };
      }
      const key = elemKey(op.value as Json);
      const entry = (set[key] ??= { added: 0, removed: 0, elem: op.value as Json });
      const hn = Number(h);
      if (adding) entry.added = Math.max(entry.added, hn);
      else entry.removed = Math.max(entry.removed, hn);
      const present = Object.values(set)
        .filter((e) => e.added > e.removed || (e.added === e.removed && e.added > 0 && adding))
        .sort((a, b) => a.added - b.added)
        .map((e) => e.elem);
      setPath(doc, path, present);
      return true;
    }
    case "delete": {
      const was = isDeleted(m);
      const cur = m.deleted === null ? 0n : hlcFromWire(m.deleted as any);
      m.deleted = hlcToWire(h > cur ? h : cur) as number;
      return isDeleted(m) !== was;
    }
  }
  return false;
}

function randomActor(): string {
  const b = new Uint8Array(16);
  if (typeof crypto !== "undefined" && crypto.getRandomValues) crypto.getRandomValues(b);
  else for (let i = 0; i < 16; i++) b[i] = Math.floor(Math.random() * 256);
  return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
}

function uuidv7(): string {
  const b = new Uint8Array(16);
  if (typeof crypto !== "undefined" && crypto.getRandomValues) crypto.getRandomValues(b);
  else for (let i = 0; i < 16; i++) b[i] = Math.floor(Math.random() * 256);
  const ms = BigInt(Date.now());
  for (let i = 0; i < 6; i++) b[i] = Number((ms >> BigInt(8 * (5 - i))) & 0xffn);
  b[6] = (b[6] & 0x0f) | 0x70;
  b[8] = (b[8] & 0x3f) | 0x80;
  const h = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

/** Minimal filter matching for offline `find` (equality and a few operators). */
function matchFilter(doc: Doc, filter: Doc): boolean {
  return localMatches(filter, doc);
}
function eq(v: Json | undefined, t: Json): boolean {
  if (Array.isArray(v) && !Array.isArray(t)) return v.some((e) => eq(e, t));
  if (v === undefined) return t === null;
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
  readonly actor: string;
  private hlc: Hlc;
  private seq = 0;
  private data: { [coll: string]: { [idKey: string]: Stored } } = {};
  private clock: Clock = {};
  private outbox: WireOp[] = [];
  private storage?: StorageLike;
  private key: string;
  private listeners = new Set<(coll: string) => void>();
  readonly db: string;

  constructor(opts: OfflineStoreOptions = {}) {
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

  onChange(cb: (coll: string) => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  /** Collections are keyed by their full `database.collection` name, the
   *  same name the server uses in its operation log, so pulled operations
   *  land in the same bucket a local `collection("todos")` writes to. */
  qualify(name: string): string {
    return name.includes(".") ? name : `${this.db}.${name}`;
  }
  collection(name: string): OfflineCollection {
    return new OfflineCollection(this, this.qualify(name));
  }

  /** Pending operations not yet acknowledged by a server. */
  pending(): number {
    return this.outbox.length;
  }

  getClock(): Clock {
    return { ...this.clock };
  }

  // ---- internal application (local and remote share one path)

  private bucket(coll: string) {
    return (this.data[coll] ??= {});
  }
  private idKey(id: Json): string {
    return JSON.stringify(id);
  }

  applyLocal(coll: string, id: Json, kind: WireOp["op"], path?: string, value?: Json): void {
    const h = this.hlc.now();
    const op: WireOp = { hlc: hlcToWire(h) as number, actor: this.actor, seq: this.seq++, coll, id, op: kind };
    if (path !== undefined) op.path = path;
    if (value !== undefined) op.value = value;
    this.applyOp(op);
    this.outbox.push(op);
    this.clock[this.actor] = op.hlc;
    this.persist();
    this.emit(coll);
  }

  /** Apply an op from anywhere; idempotent against the vector clock. */
  applyOp(op: WireOp): boolean {
    const b = this.bucket(op.coll);
    const k = this.idKey(op.id);
    const st = (b[k] ??= { doc: {}, meta: newMeta() });
    const changed = applyOp(st.doc, st.meta, op);
    if (!("_id" in st.doc)) st.doc._id = op.id;
    return changed;
  }

  applyRemote(ops: WireOp[]): number {
    let n = 0;
    const touched = new Set<string>();
    // Ops of one commit share an hlc (and differ by seq), so decide what is
    // new against the clock as it was before this batch, not op by op.
    const before: { [actor: string]: bigint } = {};
    for (const [actor, h] of Object.entries(this.clock)) before[actor] = hlcFromWire(h as any);
    for (const op of ops) {
      const h = hlcFromWire(op.hlc as any);
      if (op.actor === this.actor || h <= (before[op.actor] ?? 0n)) continue;
      this.hlc.observe(h);
      this.applyOp(op);
      const cur = this.clock[op.actor];
      if (cur === undefined || h > hlcFromWire(cur as any)) this.clock[op.actor] = op.hlc;
      touched.add(op.coll);
      n++;
    }
    if (n) this.persist();
    for (const c of touched) this.emit(c);
    return n;
  }

  read(coll: string, id: Json): Doc | null {
    const st = this.bucket(coll)[this.idKey(id)];
    if (!st || isDeleted(st.meta)) return null;
    return structuredClone(st.doc);
  }
  readAll(coll: string): Doc[] {
    return Object.values(this.bucket(coll)).filter((s) => !isDeleted(s.meta)).map((s) => structuredClone(s.doc));
  }

  /**
   * Two-way sync with a server. Pushes the outbox, then pulls everything
   * newer than our clock. Safe to call repeatedly and after failures: the
   * outbox is only cleared once the server acknowledged it.
   */
  async sync(client: Mmdb, collections?: string[], batch = 500): Promise<{ pushed: number; pulled: number }> {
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
      if (!r.ops.length) break;
      pulled += this.applyRemote(r.ops);
      // advance the clock even for ops we skipped so paging terminates
      for (const op of r.ops) {
        const cur = this.clock[op.actor] ?? 0;
        if (hlcFromWire(op.hlc as any) > hlcFromWire(cur as any)) this.clock[op.actor] = op.hlc;
      }
      this.persist();
      if (r.ops.length < batch) break;
    }
    return { pushed, pulled };
  }

  /** Keep syncing on an interval while online. Returns a stop function. */
  autoSync(client: Mmdb, everyMs = 5000, collections?: string[], onError?: (e: unknown) => void): () => void {
    let stopped = false;
    const tick = async () => {
      if (stopped) return;
      try {
        if (typeof navigator === "undefined" || navigator.onLine !== false) await this.sync(client, collections);
      } catch (e) {
        onError?.(e);
      }
      if (!stopped) setTimeout(tick, everyMs);
    };
    tick();
    return () => {
      stopped = true;
    };
  }

  private emit(coll: string) {
    for (const l of this.listeners) l(coll);
  }

  private persist() {
    if (!this.storage) return;
    this.storage.setItem(this.key, JSON.stringify({ actor: this.actor, hlc: hlcToWire(this.hlc.now()), seq: this.seq, data: this.data, clock: this.clock, outbox: this.outbox }));
  }
  private load(): { actor: string; hlc: number | string; seq: number; data: any; clock: Clock; outbox: WireOp[] } | null {
    if (!this.storage) return null;
    const s = this.storage.getItem(this.key);
    if (!s) return null;
    try {
      return JSON.parse(s);
    } catch {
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
  constructor(private store: OfflineStore, readonly name: string) {}

  insert(doc: Doc): Json {
    const id = doc._id ?? uuidv7();
    const { _id, ...rest } = doc;
    this.store.applyLocal(this.name, id, "insert", undefined, rest);
    return id;
  }
  get(id: Json): Doc | null {
    return this.store.read(this.name, id);
  }
  /** Query local documents with the same filter language as the server. */
  find(filter: Doc = {}, opts: LocalFindOptions = {}): Doc[] {
    const docs = this.store.readAll(this.name).filter((d) => localMatches(filter, d));
    return applyFindOptions(docs, opts);
  }
  findOne(filter: Doc = {}, opts: LocalFindOptions = {}): Doc | null {
    return this.find(filter, { ...opts, limit: 1 })[0] ?? null;
  }
  count(filter: Doc = {}): number {
    return this.find(filter).length;
  }
  /** Run an aggregation pipeline locally ($match, $group, $sort, $unwind, $knn, $window.$timeBucket, ...). */
  aggregate(pipeline: Doc[], vars: Doc = {}): Doc[] {
    return localAggregate(this.store.readAll(this.name), pipeline, vars);
  }
  /** Update operators: $set, $unset, $inc, $addToSet, $pull (value), $push (LWW of the resulting array). */
  update(filter: Doc, update: Doc): number {
    const docs = this.find(filter);
    for (const d of docs) this.applyUpdate(d._id as Json, d, update);
    return docs.length;
  }
  private applyUpdate(id: Json, current: Doc, update: Doc) {
    for (const [op, fields] of Object.entries(update)) {
      for (const [path, v] of Object.entries(fields as Doc)) {
        if (path === "_id") continue;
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
            for (const e of Array.isArray((v as any)?.$each) ? ((v as any).$each as Json[]) : [v]) this.store.applyLocal(this.name, id, "add", path, e);
            break;
          case "$pull":
            this.store.applyLocal(this.name, id, "rem", path, v);
            break;
          case "$push": {
            const arr = Array.isArray(getPath(current, path)) ? [...(getPath(current, path) as Json[])] : [];
            arr.push(...(Array.isArray((v as any)?.$each) ? ((v as any).$each as Json[]) : [v]));
            this.store.applyLocal(this.name, id, "set", path, arr);
            break;
          }
          default:
            throw new Error(`OfflineStore: unsupported update operator ${op}`);
        }
      }
    }
  }
  delete(filter: Doc): number {
    const docs = this.find(filter);
    for (const d of docs) this.store.applyLocal(this.name, d._id as Json, "delete");
    return docs.length;
  }
}
