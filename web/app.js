// mmdb console bootstrap: shell, session, database selector, theme, palette, routing.

import { db, prefs, savePrefs, server, getSession, setSession, onUnauthorized, call, el, btn, chip, icon, field, toggle, errorBox, notice, setStatus, toast, openModal, closeModal, confirmDialog, applyTheme, cycleMode, ACCENTS, dbState, refreshDatabases, selectDatabase, listCollections, views, NAV, viewTitle, navigate, isAdmin, isStatus, describeError } from "./js/core.js";
import "./js/views-data.js";
import "./js/views-ops.js";
import "./js/views-cluster.js";

// Nothing a view does may surface as an uncaught rejection: show it and keep the shell alive.
addEventListener("unhandledrejection", (e) => { e.preventDefault(); toast(describeError(e.reason), "bad"); });
addEventListener("error", (e) => { if (e.message) toast(`Script error: ${e.message}`, "bad"); });

applyTheme();

const $ = (id) => document.getElementById(id);
const main = $("main");
const authScreen = $("auth");

// ------------------------------------------------------------ navigation

function buildNav() {
  const nav = $("nav"); nav.textContent = "";
  for (const g of NAV) {
    const items = g.items.filter((i) => !i.admin || isAdmin());
    if (!items.length) continue;
    nav.appendChild(el("div", { class: "nav-group" }, el("div", { class: "nav-label" }, g.group), items.map((i) => el("a", { href: `#${i.key}`, class: "nav-item", dataset: { view: i.key }, onclick: closeSidebarOnMobile }, icon(i.icon), el("span", {}, i.label)))));
  }
}
function closeSidebarOnMobile() { if (innerWidth < 900) document.body.classList.remove("nav-open"); }
$("nav-toggle").addEventListener("click", () => document.body.classList.toggle("nav-open"));
$("nav-collapse").addEventListener("click", () => { savePrefs({ collapsed: !prefs.collapsed }); document.body.classList.toggle("nav-collapsed", prefs.collapsed); });
document.body.classList.toggle("nav-collapsed", !!prefs.collapsed);

let currentRoot = null;
function route() {
  const name = (location.hash || "#home").slice(1).split("?")[0];
  const key = views[name] ? name : "home";
  if (currentRoot) currentRoot.dispatchEvent(new Event("view-leave"));
  document.querySelectorAll("#nav .nav-item").forEach((a) => a.classList.toggle("active", a.dataset.view === key));
  document.title = `${viewTitle(key)} - mmdb`;
  main.textContent = "";
  currentRoot = el("div", { class: "view stack" });
  main.appendChild(currentRoot);
  try { views[key](currentRoot); } catch (e) { currentRoot.appendChild(errorBox(e)); }
  main.scrollTop = 0;
  main.focus({ preventScroll: true });
}
addEventListener("hashchange", route);
addEventListener("mmdb:db", () => {
  renderDbSelect();
  // Every view is scoped to the selected database: rebuild it rather than
  // trusting each view to listen for the change.
  if (currentRoot && !document.getElementById("auth-overlay")?.classList.contains("open")) route();
});

// ------------------------------------------------------------ database selector

function renderDbSelect() {
  const b = $("db-current"); b.textContent = ""; b.append(icon("db"), el("span", { "data-db-name": "" }, dbState.current), icon("chevron", "rot"));
}
async function openDbMenu() {
  const list = el("div", { class: "menu-list" });
  const render = () => {
    list.textContent = "";
    for (const d of dbState.list) {
      list.appendChild(el("button", { type: "button", class: "menu-item" + (d.name === dbState.current ? " active" : ""), onclick: () => { selectDatabase(d.name); closeMenu(); } }, icon(d.name === dbState.current ? "check" : "db"), el("span", { class: "grow" }, d.name), d.collections !== undefined ? el("span", { class: "muted" }, `${d.collections} coll`) : null));
    }
  };
  render();
  const actions = el("div", { class: "menu-actions" },
    server.databasesAvailable ? btn("New database", () => { closeMenu(); createDatabase(); }, { size: "small", icon: "plus" }) : el("span", { class: "muted" }, "This server has a single database"),
    server.databasesAvailable && isAdmin() && dbState.current !== "default" ? btn("Drop current", () => { closeMenu(); dropDatabase(dbState.current); }, { size: "small", kind: "danger" }) : null);
  openMenu($("db-current"), el("div", { class: "menu" }, el("div", { class: "menu-title" }, "Databases"), list, actions));
}
function createDatabase() {
  const name = el("input", { id: "ndb-name", placeholder: "shop", pattern: "[A-Za-z0-9_-]{1,64}" }); const err = el("div");
  openModal("New database", el("div", { class: "stack" }, field("Name", name, "letters, digits, _ and -"), err), [btn("Cancel", closeModal), btn("Create", async () => { try { await call({ createDatabase: name.value.trim(), db: null }); toast(`Created ${name.value.trim()}`); closeModal(); await refreshDatabases(); selectDatabase(name.value.trim()); } catch (e) { setStatus(err, errorBox(e)); } }, { kind: "primary" })]);
  name.focus();
}
async function dropDatabase(name) {
  if (!(await confirmDialog("Drop database", `Drop database "${name}" and every collection in it? This cannot be undone.`, "Drop database"))) return;
  try { const r = await call({ dropDatabase: name, db: null }); toast(`Dropped ${name} (${r.dropped ?? "?"} collections)`); await refreshDatabases(); selectDatabase("default"); } catch (e) { toast(describeError(e), "bad"); }
}
$("db-current").addEventListener("click", openDbMenu);

// ------------------------------------------------------------ menus (anchored popovers)

let openMenuEl = null;
function openMenu(anchor, content) {
  closeMenu();
  const r = anchor.getBoundingClientRect();
  const pop = el("div", { class: "popover", role: "dialog" }, content);
  pop.style.top = `${r.bottom + 6}px`;
  pop.style.left = `${Math.min(r.left, innerWidth - 320)}px`;
  document.body.appendChild(pop);
  openMenuEl = pop;
  setTimeout(() => addEventListener("pointerdown", onOutside), 0);
}
function onOutside(e) { if (openMenuEl && !openMenuEl.contains(e.target)) closeMenu(); }
function closeMenu() { if (openMenuEl) { openMenuEl.remove(); openMenuEl = null; } removeEventListener("pointerdown", onOutside); }

// ------------------------------------------------------------ theme menu

function openThemeMenu() {
  const modeSeg = el("div", { class: "seg" }, ["system", "light", "dark"].map((m) => el("button", { type: "button", "aria-pressed": String(prefs.mode === m), onclick: (e) => { savePrefs({ mode: m }); applyTheme(); modeSeg.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", String(b === e.currentTarget))); } }, m)));
  const accents = el("div", { class: "swatches" }, ACCENTS.map((a) => el("button", { type: "button", class: "swatch", dataset: { accent: a }, title: a, "aria-pressed": String(prefs.accent === a), onclick: () => { savePrefs({ accent: a }); applyTheme(); accents.querySelectorAll(".swatch").forEach((s) => s.setAttribute("aria-pressed", String(s.dataset.accent === a))); } }, el("span", { class: "swatch-dot" }), a)));
  const density = el("div", { class: "seg" }, ["comfortable", "compact"].map((m) => el("button", { type: "button", "aria-pressed": String(prefs.density === m), onclick: (e) => { savePrefs({ density: m }); applyTheme(); density.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", String(b === e.currentTarget))); } }, m)));
  const size = el("div", { class: "seg" }, [["s", "A-"], ["m", "A"], ["l", "A+"]].map(([v, l]) => el("button", { type: "button", "aria-pressed": String(prefs.fontSize === v), onclick: (e) => { savePrefs({ fontSize: v }); applyTheme(); size.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", String(b === e.currentTarget))); } }, l)));
  openMenu($("theme-btn"), el("div", { class: "menu stack" }, el("div", { class: "menu-title" }, "Appearance"), field("Mode", modeSeg), field("Accent", accents), field("Density", density), field("Text size", size)));
}
$("theme-btn").addEventListener("click", openThemeMenu);

// ------------------------------------------------------------ user menu and auth

function renderUser() {
  const u = getSession().user;
  const b = $("user-btn"); b.textContent = "";
  if (!server.authAvailable) { b.append(icon("user"), el("span", {}, "no login")); b.title = "This server has no user accounts"; return; }
  if (!server.authRequired && !u) { b.append(icon("user"), el("span", {}, "open access")); return; }
  b.append(icon("user"), el("span", {}, u ? u.name : "sign in"));
}
function openUserMenu() {
  const u = getSession().user;
  const items = [];
  if (u) {
    items.push(el("div", { class: "menu-title" }, u.name), el("div", { class: "row tight", style: "padding: 0 10px 8px" }, (u.roles || []).map((r) => chip(r, r === "admin" ? "warn" : "neutral"))));
    items.push(el("button", { type: "button", class: "menu-item", onclick: () => { closeMenu(); changePassword(); } }, icon("key"), el("span", {}, "Change password")));
    if (isAdmin()) items.push(el("button", { type: "button", class: "menu-item", onclick: () => { closeMenu(); navigate("users"); } }, icon("users"), el("span", {}, "Manage users")));
    items.push(el("button", { type: "button", class: "menu-item", onclick: async () => { closeMenu(); try { await db.auth.logout(); } catch { /* token may already be invalid */ } setSession({}); toast("Signed out"); await boot(); } }, icon("logout"), el("span", {}, "Sign out")));
  } else if (server.authAvailable) {
    items.push(el("div", { class: "menu-title" }, server.authRequired ? "Not signed in" : "Open access (no users yet)"));
    items.push(el("button", { type: "button", class: "menu-item", onclick: () => { closeMenu(); showAuth(server.setupRequired ? "setup" : "login"); } }, icon("user"), el("span", {}, server.setupRequired ? "Create the first administrator" : "Sign in")));
  }
  openMenu($("user-btn"), el("div", { class: "menu" }, items));
}
$("user-btn").addEventListener("click", openUserMenu);

function changePassword() {
  const u = getSession().user; if (!u) return;
  const pw = el("input", { id: "cp-pw", type: "password", autocomplete: "new-password" }); const pw2 = el("input", { id: "cp-pw2", type: "password", autocomplete: "new-password" }); const err = el("div");
  openModal("Change password", el("div", { class: "stack" }, field("New password", pw), field("Repeat", pw2), err), [btn("Cancel", closeModal), btn("Change", async () => { try { if (pw.value.length < 6) throw new Error("Use at least 6 characters"); if (pw.value !== pw2.value) throw new Error("Passwords do not match"); await db.auth.updateUser(u.name, { password: pw.value }); toast("Password changed"); closeModal(); } catch (e) { setStatus(err, errorBox(e)); } }, { kind: "primary" })]);
}

let authShowing = null;
function showAuth(mode) {
  // A background request that gets a 401 while the form is open must not
  // rebuild it under the user's hands.
  if (authShowing === mode && authScreen.childElementCount) return;
  authShowing = mode;
  document.body.classList.add("auth-mode");
  authScreen.textContent = "";
  const user = el("input", { id: "auth-user", autocomplete: "username", placeholder: "admin", required: true });
  const pw = el("input", { id: "auth-pw", type: "password", autocomplete: mode === "setup" ? "new-password" : "current-password", required: true });
  const pw2 = mode === "setup" ? el("input", { id: "auth-pw2", type: "password", autocomplete: "new-password", required: true }) : null;
  const err = el("div");
  const form = el("form", { class: "auth-card", onsubmit: async (e) => {
    e.preventDefault();
    setStatus(err, null);
    try {
      if (mode === "setup") {
        if (pw.value.length < 6) throw new Error("Use at least 6 characters");
        if (pw.value !== pw2.value) throw new Error("Passwords do not match");
        const s = await db.auth.setup(user.value.trim(), pw.value);
        setSession({ token: s.token, user: s.user });
        toast(`Welcome, ${s.user.name}. You are the first administrator.`);
      } else {
        const s = await db.auth.login(user.value.trim(), pw.value);
        setSession({ token: s.token, user: s.user });
        toast(`Signed in as ${s.user.name}`);
      }
      form.reset();
      await boot();
    } catch (e2) { setStatus(err, errorBox(isStatus(e2, 401) ? "Wrong user name or password" : e2)); }
  } },
    el("div", { class: "auth-brand" }, el("span", { class: "logo" }, "mmdb"), el("span", { class: "muted" }, server.version ? `server ${server.version}` : "")),
    el("h1", {}, mode === "setup" ? "Create the first administrator" : "Sign in"),
    el("p", { class: "muted" }, mode === "setup" ? "This server has no users yet. The account you create here gets the admin role and can add more users." : "Use your mmdb user account. Sessions expire after 24 hours of inactivity."),
    field("User name", user), field("Password", pw), pw2 ? field("Repeat password", pw2) : null, err,
    el("div", { class: "row between" }, btn(mode === "setup" ? "Create and sign in" : "Sign in", null, { kind: "primary" }), mode === "login" && !server.authRequired ? btn("Continue without signing in", () => hideAuth(), { kind: "ghost" }) : null));
  form.querySelector(".btn.primary").type = "submit";
  authScreen.appendChild(el("div", { class: "auth-wrap" }, form, el("p", { class: "auth-foot muted" }, "mmdb console. Everything you do here runs against ", el("code", {}, prefs.url))));
  user.focus();
}
function hideAuth() {
  authShowing = null; document.body.classList.remove("auth-mode"); authScreen.textContent = ""; }

onUnauthorized(() => { closeMenu(); closeModal(); if (getSession().token) { setSession({}); toast("Your session expired. Sign in again.", "bad"); } showAuth("login"); });

// ------------------------------------------------------------ command palette and shortcuts

function openPalette() {
  const input = el("input", { id: "palette-input", placeholder: "Jump to a view, collection or action", autocomplete: "off" });
  const list = el("div", { class: "palette-list", role: "listbox" });
  let items = [];
  for (const g of NAV) for (const i of g.items) if (!i.admin || isAdmin()) items.push({ label: i.label, hint: g.group, icon: i.icon, run: () => navigate(i.key) });
  items.push({ label: "New collection", hint: "action", icon: "plus", run: () => { navigate("collections"); setTimeout(() => { const b = [...document.querySelectorAll(".btn.primary")].find((x) => x.textContent.includes("New collection")); if (b) b.click(); }, 50); } });
  items.push({ label: "New database", hint: "action", icon: "db", run: createDatabase });
  items.push({ label: "Cycle theme mode", hint: "action", icon: "palette", run: cycleMode });
  items.push({ label: "Keyboard shortcuts", hint: "help", icon: "help", run: showHelp });
  for (const d of dbState.list) items.push({ label: `Switch to database ${d.name}`, hint: "database", icon: "db", run: () => selectDatabase(d.name) });
  listCollections().then((cols) => { for (const c of cols) items.push({ label: `Browse ${c.short}`, hint: "collection", icon: "table", run: () => { localStorage.setItem("mmdb-ui-coll", c.short); navigate("documents"); } }); render(); }).catch(() => {});
  let sel = 0;
  const render = () => {
    const q = input.value.trim().toLowerCase();
    const hits = items.filter((i) => !q || i.label.toLowerCase().includes(q) || i.hint.includes(q)).slice(0, 12);
    list.textContent = "";
    hits.forEach((h, idx) => list.appendChild(el("button", { type: "button", class: "palette-item" + (idx === sel ? " active" : ""), role: "option", "aria-selected": String(idx === sel), onclick: () => { closeModal(); h.run(); } }, icon(h.icon), el("span", { class: "grow" }, h.label), el("span", { class: "muted" }, h.hint))));
    list.hits = hits;
  };
  input.addEventListener("input", () => { sel = 0; render(); });
  input.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown") { sel = Math.min(sel + 1, (list.hits || []).length - 1); render(); e.preventDefault(); }
    else if (e.key === "ArrowUp") { sel = Math.max(sel - 1, 0); render(); e.preventDefault(); }
    else if (e.key === "Enter") { const h = (list.hits || [])[sel]; if (h) { closeModal(); h.run(); } }
  });
  openModal("Go to", el("div", { class: "palette" }, input, list), [], {});
  render();
  input.focus();
}
function showHelp() {
  const rows = [["Ctrl K or /", "Open the command palette"], ["g then h / c / d / q / i", "Go to dashboard, collections, documents, query, indexes"], ["g then a / m / r / x / e", "Go to ask, memory, replication, sharding, metrics"], ["t", "Cycle theme mode"], ["Ctrl Enter", "Run the query or filter in the focused editor"], ["Esc", "Close dialogs and menus"], ["?", "This help"]];
  openModal("Keyboard shortcuts", el("table", { class: "table" }, el("tbody", {}, rows.map(([k, d]) => el("tr", {}, el("td", {}, el("kbd", {}, k)), el("td", {}, d))))), [btn("Close", closeModal)]);
}
let chord = null;
addEventListener("keydown", (e) => {
  const inField = /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement && document.activeElement.tagName) || (document.activeElement && document.activeElement.isContentEditable);
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") { e.preventDefault(); openPalette(); return; }
  if (e.key === "Escape") { closeMenu(); const m = $("modal"); if (!m.classList.contains("hidden")) closeModal(); return; }
  if (inField || e.ctrlKey || e.metaKey || e.altKey) return;
  if (e.key === "/") { e.preventDefault(); openPalette(); return; }
  if (e.key === "?") { showHelp(); return; }
  if (e.key === "t") { cycleMode(); return; }
  if (e.key === "g") { chord = Date.now(); return; }
  if (chord && Date.now() - chord < 1500) { const map = { h: "home", c: "collections", d: "documents", q: "query", i: "indexes", s: "sync", u: "users", a: "ask", m: "memory", r: "replication", x: "sharding", e: "cluster" }; if (map[e.key]) navigate(map[e.key]); chord = null; }
});
$("palette-btn").addEventListener("click", openPalette);
$("modal").addEventListener("pointerdown", (e) => { if (e.target === e.currentTarget) closeModal(); });
$("help-btn").addEventListener("click", showHelp);

// ------------------------------------------------------------ boot

async function boot() {
  hideAuth();
  const badge = $("server-badge");
  try {
    const p = await db.ping();
    server.version = p.version || ""; server.reachable = true;
    badge.textContent = `v${server.version} at ${new URL(prefs.url).host}`;
  } catch (e) {
    if (isStatus(e, 401) || isStatus(e, 403)) {
      // reachable, but this session is not signed in: the auth status below decides
      server.reachable = true;
      badge.textContent = `at ${new URL(prefs.url).host}`;
    } else {
      badge.textContent = "unreachable";
      main.textContent = ""; main.appendChild(el("div", { class: "view stack" }, errorBox(e), notice("Check the server URL under Admin, or start the server with `mmdb serve <store>`.")));
      renderUser();
      return;
    }
  }
  // auth capability
  try {
    const st = await db.auth.status();
    server.authAvailable = true; server.authRequired = !!st.authRequired; server.setupRequired = !!st.setupRequired;
    if (st.user) setSession({ token: getSession().token, user: st.user });
    else if (getSession().token) setSession({});
    if (st.setupRequired) { renderUser(); showAuth("setup"); return; }
    if (st.authRequired && !st.user) { renderUser(); showAuth("login"); return; }
  } catch (e) {
    if (isStatus(e, 404)) { server.authAvailable = false; server.authRequired = false; }
    else if (isStatus(e, 401)) { setSession({}); server.authAvailable = true; server.authRequired = true; renderUser(); showAuth("login"); return; }
    else { toast(describeError(e), "bad"); }
  }
  renderUser();
  buildNav();
  try { await refreshDatabases(); } catch (e) { toast(describeError(e), "bad"); }
  renderDbSelect();
  route();
}
boot();
