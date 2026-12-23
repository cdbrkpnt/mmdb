#!/usr/bin/env node
// Builds the mmdb documentation site: Markdown under docs/site -> static HTML under web/docs.
// No dependencies. Usage: node scripts/build-docs.mjs [--check]
import { readFileSync, writeFileSync, mkdirSync, readdirSync, statSync, rmSync, existsSync } from "node:fs";
import { join, dirname, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const SRC = join(ROOT, "docs", "site");
const OUT = join(ROOT, "web", "docs");

const SECTIONS = [
  ["introduction", "Introduction"],
  ["getting-started", "Getting started"],
  ["concepts", "Concepts"],
  ["guides", "Guides"],
  ["operations", "Operations"],
  ["reference", "Reference"],
  ["architecture", "Architecture"],
  ["benchmarks", "Benchmarks"],
  ["roadmap", "Roadmap"],
];

const TAB_LABELS = { curl: "curl", cli: "CLI", shell: "CLI", sh: "Shell", bash: "Shell", js: "JavaScript", javascript: "JavaScript", ts: "TypeScript", json: "JSON", rust: "Rust", toml: "TOML", text: "Text", mongosh: "mongosh", python: "Python" };

// ------------------------------------------------------------------ markdown
const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const slug = (s) => s.toLowerCase().replace(/<[^>]+>/g, "").replace(/[`*_]/g, "").replace(/[^a-z0-9\s-]/g, "").trim().replace(/\s+/g, "-").slice(0, 80);

function inline(text, ctx) {
  const codes = [];
  text = text.replace(/`([^`]+)`/g, (_, c) => { codes.push(`<code>${esc(c)}</code>`); return `\u0000${codes.length - 1}\u0000`; });
  text = esc(text);
  text = text.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_, t, href) => `<a href="${esc(ctx.link(href))}"${/^https?:/.test(href) ? ' target="_blank" rel="noopener"' : ""}>${t}</a>`);
  text = text.replace(/&lt;(https?:\/\/[^&]+)&gt;/g, (_, u) => `<a href="${u}" target="_blank" rel="noopener">${u}</a>`);
  text = text.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  text = text.replace(/(^|[\s(])\*([^*\s][^*]*)\*(?=[\s).,;:!?]|$)/g, "$1<em>$2</em>");
  text = text.replace(/(^|[\s(])_([^_\s][^_]*)_(?=[\s).,;:!?]|$)/g, "$1<em>$2</em>");
  return text.replace(/\u0000(\d+)\u0000/g, (_, i) => codes[+i]);
}

function parseFrontMatter(src) {
  const m = /^---\n([\s\S]*?)\n---\n?/.exec(src);
  const meta = {};
  if (!m) return { meta, body: src };
  for (const line of m[1].split("\n")) {
    const i = line.indexOf(":");
    if (i > 0) meta[line.slice(0, i).trim()] = line.slice(i + 1).trim().replace(/^"|"$/g, "");
  }
  return { meta, body: src.slice(m[0].length) };
}

function codeBlock(lang, lines) {
  const label = TAB_LABELS[lang] || lang || "";
  return `<div class="code"><div class="code-head"><span>${esc(label)}</span><button type="button" class="copy" aria-label="Copy code">Copy</button></div><pre><code class="lang-${esc(lang || "text")}">${esc(lines.join("\n"))}</code></pre></div>`;
}

function render(md, ctx) {
  const lines = md.split("\n");
  const out = [];
  const headings = [];
  let i = 0;
  const peek = () => lines[i];
  function block() {
    const line = lines[i];
    if (line === undefined) return false;
    if (/^\s*$/.test(line)) { i++; return true; }
    if (line.startsWith(":::tabs")) {
      i++;
      const tabs = [];
      while (i < lines.length && !/^:::\s*$/.test(lines[i])) {
        if (/^```/.test(lines[i])) {
          const lang = lines[i].slice(3).trim();
          i++;
          const body = [];
          while (i < lines.length && !/^```/.test(lines[i])) body.push(lines[i++]);
          i++;
          tabs.push({ lang, body });
        } else i++;
      }
      i++;
      const id = `tabs-${out.length}`;
      out.push(`<div class="tabs" data-tabs="${id}"><div class="tab-bar" role="tablist">${tabs.map((t, k) => `<button type="button" role="tab" class="tab${k === 0 ? " active" : ""}" data-lang="${esc(t.lang)}">${esc(TAB_LABELS[t.lang] || t.lang)}</button>`).join("")}</div>${tabs.map((t, k) => `<div class="tab-panel${k === 0 ? " active" : ""}" data-lang="${esc(t.lang)}">${codeBlock(t.lang, t.body)}</div>`).join("")}</div>`);
      return true;
    }
    if (/^```/.test(line)) {
      const lang = line.slice(3).trim();
      i++;
      const body = [];
      while (i < lines.length && !/^```/.test(lines[i])) body.push(lines[i++]);
      i++;
      out.push(codeBlock(lang, body));
      return true;
    }
    const h = /^(#{1,6})\s+(.*)$/.exec(line);
    if (h) {
      const level = h[1].length;
      const text = inline(h[2], ctx);
      const id = slug(h[2]);
      if (level === 2 || level === 3) headings.push({ level, text: h[2].replace(/`/g, ""), id });
      out.push(`<h${level} id="${id}">${text}<a class="anchor" href="#${id}" aria-label="Link to this section">#</a></h${level}>`);
      i++;
      return true;
    }
    if (/^(-{3,}|\*{3,})\s*$/.test(line)) { out.push("<hr>"); i++; return true; }
    if (line.startsWith(">")) {
      const q = [];
      while (i < lines.length && lines[i].startsWith(">")) q.push(lines[i++].replace(/^>\s?/, ""));
      const first = q[0] || "";
      const adm = /^\*\*(Note|Warning|Tip|Important|Caution):\*\*\s*/.exec(first);
      if (adm) {
        q[0] = first.slice(adm[0].length);
        const kind = adm[1].toLowerCase();
        out.push(`<div class="admonition ${kind}"><div class="admonition-title">${adm[1]}</div>${render(q.join("\n"), ctx).html}</div>`);
      } else out.push(`<blockquote>${render(q.join("\n"), ctx).html}</blockquote>`);
      return true;
    }
    if (/^\|/.test(line) && /^\|?\s*:?-{2,}/.test(lines[i + 1] || "")) {
      const split = (l) => l.replace(/^\|/, "").replace(/\|\s*$/, "").split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, "|"));
      const head = split(line);
      const aligns = split(lines[i + 1]).map((a) => (/^:-+:$/.test(a) ? "center" : /-+:$/.test(a) ? "right" : "left"));
      i += 2;
      const rows = [];
      while (i < lines.length && /^\|/.test(lines[i])) rows.push(split(lines[i++]));
      out.push(`<div class="table-wrap"><table><thead><tr>${head.map((c, k) => `<th style="text-align:${aligns[k] || "left"}">${inline(c, ctx)}</th>`).join("")}</tr></thead><tbody>${rows.map((r) => `<tr>${r.map((c, k) => `<td style="text-align:${aligns[k] || "left"}">${inline(c, ctx)}</td>`).join("")}</tr>`).join("")}</tbody></table></div>`);
      return true;
    }
    const li = /^(\s*)([-*]|\d+[.)])\s+(.*)$/.exec(line);
    if (li) {
      out.push(list(li[1].length));
      return true;
    }
    // raw HTML block: a line starting with a tag is passed through until a blank line
    if (/^<[a-zA-Z!/]/.test(line)) {
      const raw = [];
      while (i < lines.length && !/^\s*$/.test(lines[i])) raw.push(lines[i++]);
      out.push(raw.join("\n"));
      return true;
    }
    // paragraph
    const p = [];
    while (i < lines.length && !/^\s*$/.test(lines[i]) && !/^(#{1,6}\s|```|:::|>|\||(\s*)([-*]|\d+[.)])\s)/.test(lines[i])) p.push(lines[i++]);
    if (p.length) out.push(`<p>${inline(p.join(" "), ctx)}</p>`);
    else i++;
    return true;
  }
  function list(indent) {
    const first = /^(\s*)([-*]|\d+[.)])\s+/.exec(lines[i]);
    const ordered = /\d/.test(first[2]);
    const items = [];
    while (i < lines.length) {
      const m = /^(\s*)([-*]|\d+[.)])\s+(.*)$/.exec(lines[i]);
      if (!m || m[1].length < indent) break;
      if (m[1].length > indent) { items[items.length - 1] += list(m[1].length); continue; }
      let text = m[3];
      i++;
      while (i < lines.length && /^\s+\S/.test(lines[i]) && !/^(\s*)([-*]|\d+[.)])\s+/.test(lines[i])) text += " " + lines[i++].trim();
      items.push(`<li>${inline(text, ctx)}`);
    }
    return `<${ordered ? "ol" : "ul"}>${items.map((x) => x + "</li>").join("")}</${ordered ? "ol" : "ul"}>`;
  }
  while (i < lines.length) if (!block()) break;
  void peek;
  return { html: out.join("\n"), headings };
}

// ------------------------------------------------------------------ site
function walk(dir) {
  const out = [];
  for (const e of readdirSync(dir)) {
    const p = join(dir, e);
    if (statSync(p).isDirectory()) out.push(...walk(p));
    else if (e.endsWith(".md")) out.push(p);
  }
  return out;
}

const pages = walk(SRC).map((file) => {
  const rel = relative(SRC, file).split(sep).join("/");
  const { meta, body } = parseFrontMatter(readFileSync(file, "utf8"));
  const isIndex = rel === "index.md";
  const section = isIndex ? "" : rel.split("/")[0];
  const name = rel.replace(/\.md$/, "");
  return { file, rel, meta, body, section, name, out: isIndex ? "index.html" : `${name}.html`, depth: isIndex ? 0 : 1 };
});
const sectionIndex = Object.fromEntries(SECTIONS.map(([s], k) => [s, k]));
for (const p of pages) if (!p.meta.title) throw new Error(`${p.rel}: missing title`);
const ordered = pages.filter((p) => p.out !== "index.html").sort((a, b) => (sectionIndex[a.section] - sectionIndex[b.section]) || (Number(a.meta.order || 999) - Number(b.meta.order || 999)) || a.name.localeCompare(b.name));
for (const p of pages) if (p.section && sectionIndex[p.section] === undefined) throw new Error(`${p.rel}: unknown section folder ${p.section}`);

const shell = readFileSync(join(SRC, "_shell.html"), "utf8");

function buildNav(current, prefix) {
  return SECTIONS.map(([s, label]) => {
    const items = ordered.filter((p) => p.section === s);
    if (!items.length) return "";
    const open = current.section === s;
    return `<details class="nav-section"${open ? " open" : ""}><summary>${esc(label)}</summary><ul>${items.map((p) => `<li><a href="${prefix}${p.out}"${p === current ? ' class="active" aria-current="page"' : ""}>${esc(p.meta.title)}</a></li>`).join("")}</ul></details>`;
  }).join("");
}

if (existsSync(OUT)) rmSync(OUT, { recursive: true });
mkdirSync(OUT, { recursive: true });
const index = [];
const generated = new Set();
for (const p of [...ordered, ...pages.filter((x) => x.out === "index.html")]) {
  const prefix = p.depth ? "../" : "";
  const ctx = { link: (href) => (href.startsWith("@/") ? prefix + href.slice(2) : href) };
  const { html, headings } = render(p.body, ctx);
  const k = ordered.indexOf(p);
  const prev = k > 0 ? ordered[k - 1] : null;
  const next = k >= 0 && k < ordered.length - 1 ? ordered[k + 1] : null;
  const toc = headings.length ? `<nav class="toc" aria-label="On this page"><div class="toc-title">On this page</div><ul>${headings.map((h) => `<li class="toc-${h.level}"><a href="#${h.id}">${esc(h.text)}</a></li>`).join("")}</ul></nav>` : "";
  const crumbs = p.section ? `<div class="crumbs"><a href="${prefix}index.html">Docs</a> <span>/</span> <span>${esc(SECTIONS.find((s) => s[0] === p.section)[1])}</span></div>` : "";
  const pager = `<div class="pager">${prev ? `<a class="pager-prev" href="${prefix}${prev.out}"><span>Previous</span>${esc(prev.meta.title)}</a>` : "<span></span>"}${next ? `<a class="pager-next" href="${prefix}${next.out}"><span>Next</span>${esc(next.meta.title)}</a>` : "<span></span>"}</div>`;
  const page = shell
    .replaceAll("{{prefix}}", () => prefix)
    .replaceAll("{{title}}", () => esc(p.meta.title))
    .replaceAll("{{summary}}", () => esc(p.meta.summary || ""))
    .replace("{{nav}}", () => buildNav(p, prefix))
    .replace("{{crumbs}}", () => crumbs)
    .replace("{{content}}", () => `<h1>${esc(p.meta.title)}</h1>${p.meta.summary ? `<p class="lede">${inline(p.meta.summary, ctx)}</p>` : ""}${html}${pager}`)
    .replace("{{toc}}", () => toc);
  const outPath = join(OUT, p.out);
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, page);
  generated.add(p.out);
  index.push({ title: p.meta.title, section: p.section ? SECTIONS.find((s) => s[0] === p.section)[1] : "", url: p.out, summary: p.meta.summary || "", headings: headings.map((h) => h.text) });
}
for (const f of ["docs.css", "docs.js"]) writeFileSync(join(OUT, f), readFileSync(join(SRC, "_" + f), "utf8"));
writeFileSync(join(OUT, "search-index.json"), JSON.stringify(index));

// link check
let broken = 0;
for (const p of [...ordered, ...pages.filter((x) => x.out === "index.html")]) {
  const html = readFileSync(join(OUT, p.out), "utf8");
  for (const m of html.matchAll(/href="([^"#]+)(#[^"]*)?"/g)) {
    const href = m[1];
    if (/^(https?:|mailto:)/.test(href)) continue;
    const target = join(dirname(join(OUT, p.out)), href);
    if (!target.startsWith(OUT)) continue; // links out of the site (the console) are not checked
    if (!existsSync(target)) { console.error(`broken link in ${p.out}: ${href}`); broken++; }
  }
}
console.log(`built ${ordered.length + 1} pages into web/docs${broken ? `, ${broken} broken links` : ""}`);
if (broken) process.exit(1);
