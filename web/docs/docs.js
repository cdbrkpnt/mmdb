/* mmdb docs: theme, navigation, tabs, copy buttons, search, highlighting, table of contents. No dependencies. */
(function () {
  "use strict";
  var prefix = (document.currentScript && document.currentScript.dataset.prefix) || "";

  // ---- theme
  var themeBtn = document.getElementById("theme-btn");
  var order = ["system", "light", "dark"];
  function getTheme() { try { return localStorage.getItem("mmdb-docs-theme") || "system"; } catch (e) { return "system"; } }
  function applyTheme(t) {
    if (t === "system") document.documentElement.removeAttribute("data-theme"); else document.documentElement.setAttribute("data-theme", t);
    if (themeBtn) { themeBtn.title = "Theme: " + t; themeBtn.textContent = t === "system" ? "Theme: auto" : t === "light" ? "Theme: light" : "Theme: dark"; }
  }
  applyTheme(getTheme());
  if (themeBtn) themeBtn.addEventListener("click", function () {
    var next = order[(order.indexOf(getTheme()) + 1) % order.length];
    try { localStorage.setItem("mmdb-docs-theme", next); } catch (e) {}
    applyTheme(next);
  });

  // ---- mobile nav
  var menu = document.getElementById("menu-btn"), backdrop = document.getElementById("backdrop");
  function toggleNav(open) { document.body.classList.toggle("nav-open", open); if (menu) menu.setAttribute("aria-expanded", String(open)); }
  if (menu) menu.addEventListener("click", function () { toggleNav(!document.body.classList.contains("nav-open")); });
  if (backdrop) backdrop.addEventListener("click", function () { toggleNav(false); });
  var active = document.querySelector(".nav-section a.active");
  if (active && active.scrollIntoView) { try { active.scrollIntoView({ block: "center" }); } catch (e) {} }

  // ---- tabs (choice remembered across the site)
  var tabPref = null;
  try { tabPref = localStorage.getItem("mmdb-docs-tab"); } catch (e) {}
  function selectTab(group, lang) {
    group.querySelectorAll(".tab").forEach(function (b) { b.classList.toggle("active", b.dataset.lang === lang); b.setAttribute("aria-selected", String(b.dataset.lang === lang)); });
    group.querySelectorAll(".tab-panel").forEach(function (p) { p.classList.toggle("active", p.dataset.lang === lang); });
  }
  document.querySelectorAll(".tabs").forEach(function (group) {
    if (tabPref && group.querySelector('.tab[data-lang="' + tabPref + '"]')) selectTab(group, tabPref);
    group.querySelectorAll(".tab").forEach(function (b) {
      b.addEventListener("click", function () {
        try { localStorage.setItem("mmdb-docs-tab", b.dataset.lang); } catch (e) {}
        document.querySelectorAll(".tabs").forEach(function (g) { if (g.querySelector('.tab[data-lang="' + b.dataset.lang + '"]')) selectTab(g, b.dataset.lang); });
      });
    });
  });

  // ---- copy buttons
  document.querySelectorAll(".copy").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var pre = btn.closest(".code").querySelector("pre");
      var text = pre.textContent;
      var done = function () { btn.textContent = "Copied"; setTimeout(function () { btn.textContent = "Copy"; }, 1500); };
      if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(text).then(done, function () { fallback(text); done(); });
      else { fallback(text); done(); }
    });
  });
  function fallback(text) {
    var ta = document.createElement("textarea"); ta.value = text; ta.style.position = "fixed"; ta.style.opacity = "0"; document.body.appendChild(ta); ta.select();
    try { document.execCommand("copy"); } catch (e) {}
    document.body.removeChild(ta);
  }

  // ---- syntax highlighting (small, regex based)
  function esc(s) { return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"); }
  var KW = /\b(const|let|var|function|return|await|async|import|export|from|new|if|else|for|of|while|class|true|false|null|try|catch|throw|typeof|fn|pub|use|struct|impl|match|mut|Some|None|Ok|Err)\b/g;
  function highlight(code, lang) {
    var src = code.textContent;
    var out = "";
    var re;
    if (lang === "json") re = /("(?:\\.|[^"\\])*")(\s*:)?|(-?\d+(?:\.\d+)?(?:e[+-]?\d+)?)|\b(true|false|null)\b/g;
    else if (lang === "js" || lang === "javascript" || lang === "ts" || lang === "rust") re = /(\/\/.*$|\/\*[\s\S]*?\*\/)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|(-?\b\d+(?:\.\d+)?\b)|\b(const|let|var|function|return|await|async|import|export|from|new|if|else|for|of|while|class|true|false|null|try|catch|throw|typeof|fn|pub|use|struct|impl|match|mut|Some|None|Ok|Err)\b/gm;
    else if (lang === "curl" || lang === "sh" || lang === "bash" || lang === "cli" || lang === "shell" || lang === "mongosh") re = /(#.*$)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')|(\s--?[a-zA-Z][\w-]*)/gm;
    else return;
    var last = 0, m;
    re.lastIndex = 0;
    while ((m = re.exec(src))) {
      out += esc(src.slice(last, m.index));
      var cls = lang === "json" ? (m[2] ? "tok-key" : m[1] ? "tok-str" : m[3] ? "tok-num" : "tok-kw")
        : (lang === "curl" || lang === "sh" || lang === "bash" || lang === "cli" || lang === "shell" || lang === "mongosh") ? (m[1] ? "tok-cmt" : m[2] ? "tok-str" : "tok-op")
        : (m[1] ? "tok-cmt" : m[2] ? "tok-str" : m[3] ? "tok-num" : "tok-kw");
      if (lang === "json" && m[2]) out += '<span class="tok-key">' + esc(m[1]) + "</span>" + esc(m[2]);
      else out += '<span class="' + cls + '">' + esc(m[0]) + "</span>";
      last = m.index + m[0].length;
    }
    out += esc(src.slice(last));
    code.innerHTML = out;
  }
  document.querySelectorAll("pre code[class^='lang-']").forEach(function (c) { highlight(c, c.className.replace("lang-", "")); });
  void KW;

  // ---- table of contents highlight
  var tocLinks = Array.prototype.slice.call(document.querySelectorAll(".toc a"));
  if (tocLinks.length && "IntersectionObserver" in window) {
    var map = {};
    tocLinks.forEach(function (a) { map[a.getAttribute("href").slice(1)] = a; });
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (e) { if (e.isIntersecting) { tocLinks.forEach(function (a) { a.classList.remove("active"); }); var a = map[e.target.id]; if (a) a.classList.add("active"); } });
    }, { rootMargin: "-10% 0px -80% 0px" });
    Object.keys(map).forEach(function (id) { var el = document.getElementById(id); if (el) io.observe(el); });
  }

  // ---- search
  var input = document.getElementById("search-input"), results = document.getElementById("search-results");
  var index = null, selected = -1;
  function loadIndex() {
    if (index) return Promise.resolve(index);
    return fetch(prefix + "search-index.json").then(function (r) { return r.json(); }).then(function (j) { index = j; return j; });
  }
  function score(entry, q) {
    var t = entry.title.toLowerCase(), s = 0;
    if (t === q) s += 100; else if (t.indexOf(q) === 0) s += 60; else if (t.indexOf(q) >= 0) s += 40;
    entry.headings.forEach(function (h) { if (h.toLowerCase().indexOf(q) >= 0) s += 15; });
    if (entry.summary.toLowerCase().indexOf(q) >= 0) s += 8;
    if (entry.section.toLowerCase().indexOf(q) >= 0) s += 3;
    return s;
  }
  function renderResults(list, q) {
    results.innerHTML = "";
    selected = -1;
    if (!list.length) { results.innerHTML = '<div class="empty">No results for "' + esc(q) + '"</div>'; results.hidden = false; return; }
    list.forEach(function (e) {
      var a = document.createElement("a");
      a.href = prefix + e.url;
      a.innerHTML = '<span class="sr-section">' + esc(e.section || "Docs") + "</span> " + esc(e.title) + (e.summary ? '<span class="sr-sum">' + esc(e.summary) + "</span>" : "");
      results.appendChild(a);
    });
    results.hidden = false;
  }
  if (input) {
    input.addEventListener("input", function () {
      var q = input.value.trim().toLowerCase();
      if (!q) { results.hidden = true; return; }
      loadIndex().then(function (idx) {
        var list = idx.map(function (e) { return { e: e, s: score(e, q) }; }).filter(function (x) { return x.s > 0; }).sort(function (a, b) { return b.s - a.s; }).slice(0, 12).map(function (x) { return x.e; });
        renderResults(list, q);
      });
    });
    input.addEventListener("keydown", function (ev) {
      var items = results.querySelectorAll("a");
      if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
        ev.preventDefault();
        if (!items.length) return;
        selected = (selected + (ev.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
        items.forEach(function (a, i) { a.classList.toggle("selected", i === selected); });
      } else if (ev.key === "Enter") { var a = items[selected >= 0 ? selected : 0]; if (a) location.href = a.href; }
      else if (ev.key === "Escape") { results.hidden = true; input.blur(); }
    });
    document.addEventListener("click", function (ev) { if (!ev.target.closest("#search")) results.hidden = true; });
    document.addEventListener("keydown", function (ev) {
      if (ev.key === "/" && document.activeElement !== input && !/INPUT|TEXTAREA/.test(document.activeElement.tagName)) { ev.preventDefault(); input.focus(); }
    });
  }
})();
