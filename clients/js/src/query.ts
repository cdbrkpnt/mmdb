/**
 * Local query engine for the offline store: filters, find options and an
 * aggregation pipeline subset that mirrors the server's semantics so that
 * a page keeps answering questions with no network at all. Covers the
 * operators applications use day to day; anything unsupported throws so
 * it is never silently wrong.
 */

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };
export type Doc = { [k: string]: Json };

// ---------------------------------------------------------------- paths

export function getPath(doc: Json, path: string): Json | undefined {
  let cur: Json | undefined = doc;
  for (const seg of path.split(".")) {
    if (cur === null || cur === undefined) return undefined;
    if (Array.isArray(cur)) {
      const i = Number(seg);
      if (Number.isInteger(i)) { cur = cur[i]; continue; }
      // multikey: descend into each element
      const out: Json[] = [];
      for (const el of cur) {
        const v = getPath(el, seg);
        if (v !== undefined) Array.isArray(v) ? out.push(...v) : out.push(v);
      }
      return out.length ? out : undefined;
    }
    if (typeof cur !== "object") return undefined;
    cur = (cur as Doc)[seg];
  }
  return cur;
}

export function setPath(doc: Doc, path: string, value: Json): void {
  const segs = path.split(".");
  let cur: any = doc;
  for (let i = 0; i < segs.length - 1; i++) {
    if (cur[segs[i]] === null || typeof cur[segs[i]] !== "object") cur[segs[i]] = {};
    cur = cur[segs[i]];
  }
  cur[segs[segs.length - 1]] = value;
}

export function removePath(doc: Doc, path: string): void {
  const segs = path.split(".");
  let cur: any = doc;
  for (let i = 0; i < segs.length - 1; i++) {
    cur = cur?.[segs[i]];
    if (cur === null || typeof cur !== "object") return;
  }
  if (cur && typeof cur === "object") delete cur[segs[segs.length - 1]];
}

// ---------------------------------------------------------------- ordering

function typeRank(v: Json | undefined): number {
  if (v === undefined || v === null) return 0;
  if (typeof v === "boolean") return 1;
  if (typeof v === "number") return 2;
  if (typeof v === "string") return 3;
  if (Array.isArray(v)) return 5;
  return 6;
}

/** Total order compatible with the server's cross-type ordering. */
export function compare(a: Json | undefined, b: Json | undefined): number {
  const ra = typeRank(a), rb = typeRank(b);
  if (ra !== rb) return ra - rb;
  switch (ra) {
    case 0: return 0;
    case 1: return Number(a) - Number(b);
    case 2: return (a as number) - (b as number);
    case 3: return (a as string) < (b as string) ? -1 : a === b ? 0 : 1;
    case 5: {
      const x = a as Json[], y = b as Json[];
      for (let i = 0; i < Math.min(x.length, y.length); i++) { const c = compare(x[i], y[i]); if (c) return c; }
      return x.length - y.length;
    }
    default: {
      const x = Object.keys(a as Doc).sort(), y = Object.keys(b as Doc).sort();
      for (let i = 0; i < Math.min(x.length, y.length); i++) {
        if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
        const c = compare((a as Doc)[x[i]], (b as Doc)[y[i]]);
        if (c) return c;
      }
      return x.length - y.length;
    }
  }
}

export function equalsAny(v: Json | undefined, target: Json): boolean {
  if (v === undefined) return target === null;
  if (compare(v, target) === 0) return true;
  return Array.isArray(v) && v.some((e) => compare(e, target) === 0);
}

function leaves(v: Json | undefined): (Json | undefined)[] {
  if (v === undefined) return [];
  return Array.isArray(v) ? [v, ...v] : [v];
}

// ---------------------------------------------------------------- filters

const STOP = new Set(["a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "is", "are", "was", "were", "be", "it", "this", "that", "with", "as", "at", "by", "from", "but", "not", "no"]);
export function tokenize(s: string): string[] {
  return s.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter((t) => t.length >= 2 && !STOP.has(t)).map(stem);
}
function stem(t: string): string {
  for (const suf of ["ingly", "edly", "ing", "ies", "ed", "ly", "es", "s"]) {
    if (t.length > suf.length + 3 && t.endsWith(suf)) return t.slice(0, -suf.length) + (suf === "ies" ? "y" : "");
  }
  return t;
}
function allText(v: Json | undefined): string {
  if (typeof v === "string") return v + " ";
  if (Array.isArray(v)) return v.map(allText).join("");
  if (v && typeof v === "object") return Object.values(v).map(allText).join("");
  return "";
}

export function matches(filter: Doc, doc: Doc): boolean {
  for (const [k, cond] of Object.entries(filter)) {
    switch (k) {
      case "$and": if (!(cond as Doc[]).every((f) => matches(f, doc))) return false; continue;
      case "$or": if (!(cond as Doc[]).some((f) => matches(f, doc))) return false; continue;
      case "$nor": if ((cond as Doc[]).some((f) => matches(f, doc))) return false; continue;
      case "$not": if (matches(cond as Doc, doc)) return false; continue;
      case "$expr": if (!truthy(evalExpr(cond, doc, {}))) return false; continue;
      case "$text": {
        const q = typeof cond === "string" ? cond : String((cond as Doc).$search ?? (cond as Doc).query ?? "");
        const have = new Set(tokenize(allText(doc)));
        if (!tokenize(q).every((t) => have.has(t))) return false;
        continue;
      }
      case "$comment": continue;
    }
    if (k.startsWith("$")) throw new Error(`unsupported filter operator ${k}`);
    if (!matchPath(getPath(doc, k), cond)) return false;
  }
  return true;
}

function isOpDoc(c: Json): c is Doc {
  return c !== null && typeof c === "object" && !Array.isArray(c) && Object.keys(c).length > 0 && Object.keys(c).every((x) => x.startsWith("$"));
}

function matchPath(v: Json | undefined, cond: Json): boolean {
  if (!isOpDoc(cond)) return equalsAny(v, cond);
  for (const [op, arg] of Object.entries(cond)) {
    let ok: boolean;
    switch (op) {
      case "$eq": ok = equalsAny(v, arg); break;
      case "$ne": ok = !equalsAny(v, arg); break;
      case "$gt": case "$gte": case "$lt": case "$lte": {
        ok = leaves(v).some((x) => {
          if (typeRank(x) !== typeRank(arg) || x === undefined) return false;
          const c = compare(x, arg);
          return op === "$gt" ? c > 0 : op === "$gte" ? c >= 0 : op === "$lt" ? c < 0 : c <= 0;
        });
        break;
      }
      case "$in": ok = (arg as Json[]).some((t) => equalsAny(v, t)); break;
      case "$nin": ok = !(arg as Json[]).some((t) => equalsAny(v, t)); break;
      case "$exists": ok = (v !== undefined) === !!arg; break;
      case "$type": {
        const want = Array.isArray(arg) ? (arg as string[]) : [String(arg)];
        const t = v === null ? "null" : Array.isArray(v) ? "array" : typeof v === "number" ? (Number.isInteger(v) ? "int" : "float") : typeof v === "string" ? "text" : typeof v === "boolean" ? "bool" : v === undefined ? "missing" : "map";
        ok = want.some((w) => w === t || (w === "number" && (t === "int" || t === "float")) || (w === "string" && t === "text") || (w === "object" && t === "map"));
        break;
      }
      case "$regex": {
        const re = new RegExp(String(arg), String((cond as Doc).$options ?? ""));
        ok = leaves(v).some((x) => typeof x === "string" && re.test(x));
        break;
      }
      case "$options": ok = true; break;
      case "$all": ok = (arg as Json[]).every((t) => equalsAny(v, t)); break;
      case "$size": ok = Array.isArray(v) && v.length === Number(arg); break;
      case "$elemMatch": ok = Array.isArray(v) && v.some((el) => (isOpDoc(arg) ? matchPath(el, arg) : el !== null && typeof el === "object" && !Array.isArray(el) && matches(arg as unknown as Doc, el as unknown as Doc))); break;
      case "$mod": { const [d, r] = arg as number[]; ok = leaves(v).some((x) => typeof x === "number" && x % d === (r ?? 0)); break; }
      case "$startsWith": ok = leaves(v).some((x) => typeof x === "string" && x.startsWith(String(arg))); break;
      case "$endsWith": ok = leaves(v).some((x) => typeof x === "string" && x.endsWith(String(arg))); break;
      case "$contains": ok = leaves(v).some((x) => typeof x === "string" && x.includes(String(arg))); break;
      case "$not": ok = !matchPath(v, arg); break;
      default: throw new Error(`unsupported filter operator ${op}`);
    }
    if (!ok) return false;
  }
  return true;
}

// ---------------------------------------------------------------- expressions

export type Vars = { [k: string]: Json };

function truthy(v: Json | undefined): boolean {
  return !(v === undefined || v === null || v === false || v === 0 || v === "");
}
function num(v: Json | undefined, op: string): number {
  if (typeof v !== "number") throw new Error(`${op}: expected number`);
  return v;
}

export function evalExpr(expr: Json, root: Doc, vars: Vars): Json {
  if (typeof expr === "string") {
    if (expr.startsWith("$$")) {
      const [name, ...rest] = expr.slice(2).split(".");
      const base: Json = name === "ROOT" || name === "CURRENT" ? root : name === "NOW" ? new Date().toISOString() : vars[name] ?? null;
      return rest.length ? getPath(base, rest.join(".")) ?? null : base;
    }
    if (expr.startsWith("$") && expr.length > 1) return getPath(root, expr.slice(1)) ?? null;
    return expr;
  }
  if (Array.isArray(expr)) return expr.map((e) => evalExpr(e, root, vars));
  if (expr !== null && typeof expr === "object") {
    const keys = Object.keys(expr);
    if (keys.length === 1 && keys[0].startsWith("$")) return applyOp(keys[0], expr[keys[0]], root, vars);
    const out: Doc = {};
    for (const [k, v] of Object.entries(expr)) out[k] = evalExpr(v, root, vars);
    return out;
  }
  return expr;
}

function args(arg: Json, root: Doc, vars: Vars): Json[] {
  return Array.isArray(arg) ? arg.map((e) => evalExpr(e, root, vars)) : [evalExpr(arg, root, vars)];
}

function applyOp(op: string, arg: Json, root: Doc, vars: Vars): Json {
  switch (op) {
    case "$literal": return arg;
    case "$add": { const a = args(arg, root, vars); if (a.some((x) => x === null)) return null; return a.reduce<number>((s, x) => s + num(x, op), 0); }
    case "$subtract": { const [x, y] = args(arg, root, vars); if (x === null || y === null) return null; return num(x, op) - num(y, op); }
    case "$multiply": { const a = args(arg, root, vars); if (a.some((x) => x === null)) return null; return a.reduce<number>((s, x) => s * num(x, op), 1); }
    case "$divide": { const [x, y] = args(arg, root, vars); if (x === null || y === null) return null; const d = num(y, op); if (d === 0) throw new Error("$divide by zero"); return num(x, op) / d; }
    case "$mod": { const [x, y] = args(arg, root, vars); return num(x, op) % num(y, op); }
    case "$abs": case "$floor": case "$ceil": case "$sqrt": case "$trunc": { const [x] = args(arg, root, vars); if (x === null) return null; const f = num(x, op); return op === "$abs" ? Math.abs(f) : op === "$floor" ? Math.floor(f) : op === "$ceil" ? Math.ceil(f) : op === "$sqrt" ? Math.sqrt(f) : Math.trunc(f); }
    case "$round": { const [x, p] = args(arg, root, vars); if (x === null) return null; const m = 10 ** Number(p ?? 0); return Math.round(num(x, op) * m) / m; }
    case "$pow": { const [x, y] = args(arg, root, vars); return Math.pow(num(x, op), num(y, op)); }
    case "$max": case "$min": {
      const flat = args(arg, root, vars).flatMap((x) => (Array.isArray(x) ? x : [x])).filter((x) => x !== null);
      if (!flat.length) return null;
      return flat.reduce((b, x) => ((op === "$max" ? compare(x, b) > 0 : compare(x, b) < 0) ? x : b));
    }
    case "$avg": case "$sum": {
      const vals = args(arg, root, vars).flatMap((x) => (Array.isArray(x) ? x : [x])).filter((x): x is number => typeof x === "number");
      if (op === "$sum") return vals.reduce((a, b) => a + b, 0);
      return vals.length ? vals.reduce((a, b) => a + b, 0) / vals.length : null;
    }
    case "$eq": case "$ne": case "$gt": case "$gte": case "$lt": case "$lte": case "$cmp": {
      const [x, y] = args(arg, root, vars); const c = compare(x, y);
      return op === "$eq" ? c === 0 : op === "$ne" ? c !== 0 : op === "$gt" ? c > 0 : op === "$gte" ? c >= 0 : op === "$lt" ? c < 0 : op === "$lte" ? c <= 0 : Math.sign(c);
    }
    case "$and": return (Array.isArray(arg) ? arg : [arg]).every((e) => truthy(evalExpr(e, root, vars)));
    case "$or": return (Array.isArray(arg) ? arg : [arg]).some((e) => truthy(evalExpr(e, root, vars)));
    case "$not": return !truthy(args(arg, root, vars)[0]);
    case "$cond": {
      const [c, t, f] = Array.isArray(arg) ? arg : [(arg as Doc).if, (arg as Doc).then, (arg as Doc).else];
      return truthy(evalExpr(c, root, vars)) ? evalExpr(t, root, vars) : evalExpr(f, root, vars);
    }
    case "$ifNull": return args(arg, root, vars).find((v) => v !== null) ?? null;
    case "$switch": {
      for (const b of ((arg as Doc).branches as Doc[]) ?? []) if (truthy(evalExpr(b.case, root, vars))) return evalExpr(b.then, root, vars);
      return (arg as Doc).default !== undefined ? evalExpr((arg as Doc).default, root, vars) : null;
    }
    case "$concat": { const a = args(arg, root, vars); if (a.some((x) => x === null)) return null; return a.map(String).join(""); }
    case "$toLower": return String(args(arg, root, vars)[0] ?? "").toLowerCase();
    case "$toUpper": return String(args(arg, root, vars)[0] ?? "").toUpperCase();
    case "$trim": return String(args(arg, root, vars)[0] ?? "").trim();
    case "$strLenCP": return [...String(args(arg, root, vars)[0] ?? "")].length;
    case "$toString": { const [x] = args(arg, root, vars); return x === null ? null : typeof x === "object" ? JSON.stringify(x) : String(x); }
    case "$toInt": { const [x] = args(arg, root, vars); return x === null ? null : Math.trunc(Number(x)); }
    case "$toDouble": { const [x] = args(arg, root, vars); return x === null ? null : Number(x); }
    case "$toBool": return truthy(args(arg, root, vars)[0]);
    case "$substr": case "$substrCP": { const [s, st, len] = args(arg, root, vars); return [...String(s ?? "")].slice(Number(st ?? 0), Number(st ?? 0) + Number(len ?? 1e9)).join(""); }
    case "$split": { const [s, sep] = args(arg, root, vars); return String(s ?? "").split(String(sep ?? " ")); }
    case "$regexMatch": { const a = arg as Doc; return new RegExp(String(evalExpr(a.regex, root, vars)), String(a.options ?? "")).test(String(evalExpr(a.input, root, vars) ?? "")); }
    case "$size": { const [x] = args(arg, root, vars); if (!Array.isArray(x)) throw new Error("$size: not an array"); return x.length; }
    case "$arrayElemAt": { const [a, i] = args(arg, root, vars); if (!Array.isArray(a)) return null; const idx = Number(i) < 0 ? a.length + Number(i) : Number(i); return a[idx] ?? null; }
    case "$first": { const [a] = args(arg, root, vars); return Array.isArray(a) ? a[0] ?? null : null; }
    case "$last": { const [a] = args(arg, root, vars); return Array.isArray(a) ? a[a.length - 1] ?? null : null; }
    case "$in": { const [x, a] = args(arg, root, vars); return Array.isArray(a) && a.some((e) => compare(e, x) === 0); }
    case "$concatArrays": { const a = args(arg, root, vars); if (a.some((x) => x === null)) return null; return a.flatMap((x) => x as Json[]); }
    case "$setUnion": { const out: Json[] = []; for (const x of args(arg, root, vars).flatMap((x) => x as Json[])) if (!out.some((e) => compare(e, x) === 0)) out.push(x); return out.sort(compare); }
    case "$slice": { const [a, n] = args(arg, root, vars); if (!Array.isArray(a)) return null; const k = Number(n); return k < 0 ? a.slice(k) : a.slice(0, k); }
    case "$filter": case "$map": {
      const a = arg as Doc; const input = evalExpr(a.input, root, vars); if (!Array.isArray(input)) return null;
      const name = String(a.as ?? "this"); const body = op === "$filter" ? a.cond : a.in; const out: Json[] = [];
      for (const el of input) { const r = evalExpr(body, root, { ...vars, [name]: el }); if (op === "$filter") { if (truthy(r)) out.push(el); } else out.push(r); }
      return out;
    }
    case "$reduce": {
      const a = arg as Doc; const input = evalExpr(a.input, root, vars); if (!Array.isArray(input)) return null;
      let acc = evalExpr(a.initialValue, root, vars);
      for (const el of input) acc = evalExpr(a.in, root, { ...vars, value: acc, this: el });
      return acc;
    }
    case "$objectToArray": { const [o] = args(arg, root, vars); return o && typeof o === "object" && !Array.isArray(o) ? Object.entries(o).map(([k, v]) => ({ k, v })) : null; }
    case "$arrayToObject": { const [a] = args(arg, root, vars); const out: Doc = {}; if (Array.isArray(a)) for (const e of a) { if (Array.isArray(e) && e.length === 2) out[String(e[0])] = e[1]; else if (e && typeof e === "object") out[String((e as Doc).k)] = (e as Doc).v; } return out; }
    case "$mergeObjects": { const out: Doc = {}; for (const o of args(arg, root, vars)) if (o && typeof o === "object" && !Array.isArray(o)) Object.assign(out, o); return out; }
    case "$type": { const [x] = args(arg, root, vars); return x === null ? "null" : Array.isArray(x) ? "array" : typeof x === "number" ? (Number.isInteger(x) ? "int" : "float") : typeof x === "string" ? "text" : typeof x === "boolean" ? "bool" : "map"; }
    case "$year": case "$month": case "$dayOfMonth": case "$hour": case "$minute": case "$second": {
      const [d] = args(arg, root, vars); const t = toDate(d); if (!t) return null;
      return op === "$year" ? t.getUTCFullYear() : op === "$month" ? t.getUTCMonth() + 1 : op === "$dayOfMonth" ? t.getUTCDate() : op === "$hour" ? t.getUTCHours() : op === "$minute" ? t.getUTCMinutes() : t.getUTCSeconds();
    }
    case "$dateTrunc": {
      const a = arg as Doc; const t = toDate(evalExpr(a.date, root, vars)); if (!t) return null;
      const unit = String(a.unit ?? "day"); const ms = t.getTime(); const size = unitMs(unit) * Number(a.binSize ?? 1);
      return { $date: new Date(Math.floor(ms / size) * size).toISOString() };
    }
    case "$dateDiff": { const a = arg as Doc; const x = toDate(evalExpr(a.startDate, root, vars)), y = toDate(evalExpr(a.endDate, root, vars)); if (!x || !y) return null; return Math.trunc((y.getTime() - x.getTime()) / unitMs(String(a.unit ?? "day"))); }
    case "$toDate": { const [d] = args(arg, root, vars); const t = toDate(d); return t ? { $date: t.toISOString() } : null; }
    case "$cosineSimilarity": case "$vectorDistance": {
      const [x, y] = args(arg, root, vars); const a = toVec(x), b = toVec(y); if (!a || !b || a.length !== b.length) return null;
      return op === "$cosineSimilarity" ? 1 - distance("cosine", a, b) : distance(String(args(arg, root, vars)[2] ?? "l2"), a, b);
    }
    default: throw new Error(`unsupported expression operator ${op}`);
  }
}

function unitMs(unit: string): number {
  switch (unit) {
    case "millisecond": case "ms": return 1;
    case "second": case "s": return 1e3;
    case "minute": case "m": return 6e4;
    case "hour": case "h": return 36e5;
    case "day": case "d": return 864e5;
    case "week": case "w": return 7 * 864e5;
    default: { const m = /^(\d+(?:\.\d+)?)(ms|s|m|h|d|w)$/.exec(unit); if (!m) throw new Error(`bad unit ${unit}`); return Number(m[1]) * unitMs(m[2]); }
  }
}
export function toDate(v: Json | undefined): Date | null {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") { const d = new Date(v); return isNaN(d.getTime()) ? null : d; }
  if (typeof v === "number") return new Date(v);
  if (typeof v === "object" && !Array.isArray(v) && typeof (v as Doc).$date === "string") return new Date((v as Doc).$date as string);
  return null;
}
export function toVec(v: Json | undefined): number[] | null {
  if (Array.isArray(v) && v.every((x) => typeof x === "number")) return v as number[];
  if (v && typeof v === "object" && !Array.isArray(v) && Array.isArray((v as Doc).$vector)) return (v as Doc).$vector as number[];
  return null;
}
export function distance(metric: string, a: number[], b: number[]): number {
  if (metric === "cosine") { let d = 0, na = 0, nb = 0; for (let i = 0; i < a.length; i++) { d += a[i] * b[i]; na += a[i] * a[i]; nb += b[i] * b[i]; } return na && nb ? 1 - d / Math.sqrt(na * nb) : 1; }
  if (metric === "dot" || metric === "ip") { let d = 0; for (let i = 0; i < a.length; i++) d += a[i] * b[i]; return -d; }
  let s = 0; for (let i = 0; i < a.length; i++) s += (a[i] - b[i]) ** 2; return Math.sqrt(s);
}

// ---------------------------------------------------------------- find options

export interface LocalFindOptions { sort?: Doc; skip?: number; limit?: number; projection?: Doc; project?: Doc }

export function sortDocs(docs: Doc[], sort: Doc): Doc[] {
  const keys = Object.entries(sort).map(([k, v]) => [k === "$score" ? "_score" : k, v === -1 || v === "desc" || (typeof v === "number" && v < 0)] as const);
  return [...docs].sort((a, b) => {
    for (const [k, desc] of keys) { const c = compare(getPath(a, k), getPath(b, k)); if (c) return desc ? -c : c; }
    return 0;
  });
}

export function project(doc: Doc, proj: Doc): Doc {
  const entries = Object.entries(proj);
  if (!entries.length) return doc;
  const plain = entries.filter(([, v]) => typeof v === "number" || typeof v === "boolean");
  const computed = entries.filter(([, v]) => !(typeof v === "number" || typeof v === "boolean"));
  const include = plain.some(([k, v]) => k !== "_id" && !!v) || computed.length > 0;
  const idExcluded = plain.some(([k, v]) => k === "_id" && !v);
  let out: Doc;
  if (include) {
    out = {};
    if (!idExcluded && doc._id !== undefined) out._id = doc._id;
    for (const [k, v] of plain) if (v && k !== "_id") { const val = getPath(doc, k); if (val !== undefined) setPath(out, k, val); }
  } else {
    out = structuredClone(doc);
    for (const [k] of plain) removePath(out, k);
  }
  for (const [k, e] of computed) setPath(out, k, evalExpr(e, doc, {}));
  return out;
}

export function applyFindOptions(docs: Doc[], opts: LocalFindOptions): Doc[] {
  let out = opts.sort ? sortDocs(docs, opts.sort) : docs;
  if (opts.skip) out = out.slice(opts.skip);
  if (opts.limit !== undefined) out = out.slice(0, opts.limit);
  const p = opts.projection ?? opts.project;
  return p ? out.map((d) => project(d, p)) : out;
}

// ---------------------------------------------------------------- pipeline

type Acc = (vals: Json[]) => Json;
const ACCS: { [op: string]: Acc } = {
  $sum: (v) => v.reduce<number>((s, x) => s + (typeof x === "number" ? x : 0), 0),
  $avg: (v) => { const n = v.filter((x): x is number => typeof x === "number"); return n.length ? n.reduce((a, b) => a + b, 0) / n.length : null; },
  $min: (v) => { const n = v.filter((x) => x !== null && x !== undefined); return n.length ? n.reduce((b, x) => (compare(x, b) < 0 ? x : b)) : null; },
  $max: (v) => { const n = v.filter((x) => x !== null && x !== undefined); return n.length ? n.reduce((b, x) => (compare(x, b) > 0 ? x : b)) : null; },
  $first: (v) => v[0] ?? null,
  $last: (v) => v[v.length - 1] ?? null,
  $push: (v) => v,
  $addToSet: (v) => { const out: Json[] = []; for (const x of v) if (!out.some((e) => compare(e, x) === 0)) out.push(x); return out; },
  $count: (v) => v.length,
  $distinct: (v) => { const s = new Set(v.map((x) => JSON.stringify(x))); return s.size; },
  $stdDevPop: (v) => { const n = v.filter((x): x is number => typeof x === "number"); if (!n.length) return null; const m = n.reduce((a, b) => a + b, 0) / n.length; return Math.sqrt(n.reduce((a, b) => a + (b - m) ** 2, 0) / n.length); },
  $mergeObjects: (v) => { const out: Doc = {}; for (const o of v) if (o && typeof o === "object" && !Array.isArray(o)) Object.assign(out, o); return out; },
};

/** Run a pipeline on documents already in memory. Mirrors the server's stages. */
export function aggregate(input: Doc[], stages: Doc[], vars: Vars = {}): Doc[] {
  let docs = input;
  for (const stage of stages) {
    const [name, arg] = Object.entries(stage)[0] ?? [];
    if (!name) continue;
    switch (name) {
      case "$match": docs = docs.filter((d) => matches(arg as Doc, d)); break;
      case "$project": docs = docs.map((d) => project(d, arg as Doc)); break;
      case "$addFields": case "$set": docs = docs.map((d) => { const o = structuredClone(d); for (const [k, e] of Object.entries(arg as Doc)) setPath(o, k, evalExpr(e, d, vars)); return o; }); break;
      case "$unset": { const paths = Array.isArray(arg) ? (arg as string[]) : [String(arg)]; docs = docs.map((d) => { const o = structuredClone(d); for (const p of paths) removePath(o, p); return o; }); break; }
      case "$replaceRoot": case "$replaceWith": { const e = name === "$replaceRoot" ? (arg as Doc).newRoot : arg; docs = docs.map((d) => evalExpr(e, d, vars) as Doc).filter((d) => d && typeof d === "object"); break; }
      case "$unwind": {
        const spec = typeof arg === "string" ? { path: arg } : (arg as Doc);
        const path = String(spec.path).replace(/^\$/, ""); const keep = !!spec.preserveNullAndEmptyArrays; const idx = spec.includeArrayIndex as string | undefined;
        const out: Doc[] = [];
        for (const d of docs) {
          const v = getPath(d, path);
          if (Array.isArray(v)) { if (!v.length && keep) out.push(d); v.forEach((el, i) => { const o = structuredClone(d); setPath(o, path, el); if (idx) o[idx] = i; out.push(o); }); }
          else if (v === undefined || v === null) { if (keep) out.push(d); }
          else out.push(d);
        }
        docs = out; break;
      }
      case "$group": {
        const spec = arg as Doc; const groups = new Map<string, { key: Json; rows: Doc[] }>();
        for (const d of docs) { const key = spec._id === undefined ? null : evalExpr(spec._id, d, vars); const k = JSON.stringify(key ?? null); const g = groups.get(k) ?? { key: key ?? null, rows: [] }; g.rows.push(d); groups.set(k, g); }
        docs = [...groups.values()].map(({ key, rows }) => {
          const out: Doc = { _id: key };
          for (const [field, accSpec] of Object.entries(spec)) {
            if (field === "_id") continue;
            const [op, e] = Object.entries(accSpec as Doc)[0];
            const acc = ACCS[op]; if (!acc) throw new Error(`unsupported accumulator ${op}`);
            const vals = op === "$count" ? rows.map(() => 1 as Json) : rows.map((r) => evalExpr(e, r, vars));
            out[field] = acc(vals);
          }
          return out;
        });
        break;
      }
      case "$sort": docs = sortDocs(docs, arg as Doc); break;
      case "$limit": docs = docs.slice(0, Number(arg)); break;
      case "$skip": docs = docs.slice(Number(arg)); break;
      case "$count": docs = [{ [String(arg)]: docs.length }]; break;
      case "$sample": { const n = Number((arg as Doc).size ?? 1); const copy = [...docs]; for (let i = copy.length - 1; i > 0; i--) { const j = Math.floor(Math.random() * (i + 1)); [copy[i], copy[j]] = [copy[j], copy[i]]; } docs = copy.slice(0, n); break; }
      case "$documents": docs = arg as Doc[]; break;
      case "$sortByCount": { const counts = new Map<string, { k: Json; n: number }>(); for (const d of docs) { const k = evalExpr(arg, d, vars); const s = JSON.stringify(k); const g = counts.get(s) ?? { k, n: 0 }; g.n++; counts.set(s, g); } docs = [...counts.values()].sort((a, b) => b.n - a.n).map(({ k, n }) => ({ _id: k, count: n })); break; }
      case "$facet": { const out: Doc = {}; for (const [k, sub] of Object.entries(arg as Doc)) out[k] = aggregate(docs, sub as Doc[], vars); docs = [out]; break; }
      case "$bucket": {
        const a = arg as Doc; const bounds = a.boundaries as Json[]; const buckets = new Map<string, Doc[]>();
        for (const d of docs) { const v = evalExpr(a.groupBy, d, vars); let key: Json = a.default ?? null; for (let i = 0; i < bounds.length - 1; i++) if (compare(v, bounds[i]) >= 0 && compare(v, bounds[i + 1]) < 0) { key = bounds[i]; break; } const s = JSON.stringify(key); buckets.set(s, [...(buckets.get(s) ?? []), d]); }
        docs = [...buckets.entries()].map(([s, rows]) => { const out: Doc = { _id: JSON.parse(s), count: rows.length }; for (const [f, spec] of Object.entries((a.output as Doc) ?? {})) { const [op, e] = Object.entries(spec as Doc)[0]; out[f] = ACCS[op](op === "$count" ? rows.map(() => 1 as Json) : rows.map((r) => evalExpr(e, r, vars))); } return out; });
        break;
      }
      case "$knn": case "$vectorSearch": {
        const a = arg as Doc; const q = toVec(evalExpr(a.query, { } as Doc, vars)); if (!q) throw new Error("$knn: query must be a vector");
        const path = String(a.path); const k = Number(a.k ?? 10); const as = String(a.as ?? "_distance"); const metric = String(a.metric ?? "cosine");
        const scored = docs.filter((d) => !a.filter || matches(a.filter as Doc, d)).map((d) => ({ d, dist: (() => { const v = toVec(getPath(d, path)); return v && v.length === q.length ? distance(metric, q, v) : Infinity; })() })).filter((x) => x.dist !== Infinity);
        scored.sort((x, y) => x.dist - y.dist);
        docs = scored.slice(0, k).map(({ d, dist }) => ({ ...d, [as]: dist }));
        break;
      }
      case "$window": {
        const a = arg as Doc;
        if (a.$timeBucket) {
          const tb = a.$timeBucket as Doc; const path = String(tb.path); const size = unitMs(String(tb.size ?? "1h"));
          const groups = new Map<string, { part: Json; bucket: number; rows: Doc[] }>();
          for (const d of docs) { const t = toDate(getPath(d, path)); if (!t) continue; const bucket = Math.floor(t.getTime() / size) * size; const part = tb.partitionBy ? evalExpr(tb.partitionBy, d, vars) : null; const key = JSON.stringify([part, bucket]); const g = groups.get(key) ?? { part, bucket, rows: [] }; g.rows.push(d); groups.set(key, g); }
          docs = [...groups.values()].sort((x, y) => x.bucket - y.bucket).map(({ part, bucket, rows }) => { const out: Doc = { bucket: { $date: new Date(bucket).toISOString() } }; if (tb.partitionBy) out.partition = part; for (const [f, spec] of Object.entries((tb.output as Doc) ?? {})) { const [op, e] = Object.entries(spec as Doc)[0]; out[f] = ACCS[op](op === "$count" ? rows.map(() => 1 as Json) : rows.map((r) => evalExpr(e, r, vars))); } return out; });
          break;
        }
        throw new Error("unsupported $window form in the offline engine");
      }
      case "$lookup": case "$traverse": case "$graphLookup": case "$search": case "$out": case "$merge": case "$fn":
        throw new Error(`${name} needs the server; run this pipeline online`);
      default: throw new Error(`unsupported pipeline stage ${name}`);
    }
  }
  return docs;
}
