// Docs sidebar search: a build-time JSON index (/docs-search.json: titles, descriptions, headings),
// searched in the browser. Keyboard: "/" focuses, arrows move, Enter opens, Escape clears.
const form = document.querySelector("[data-docs-search]");
const list = document.getElementById("docs-results");
const side = document.querySelector("[data-docs-side]");
const input = form && form.querySelector("input");
const status = form && form.querySelector("[data-docs-status]");

if (form && list && side && input) {
  form.hidden = false;
  let index = null, loading = null, active = -1, rows = [];

  const load = () => loading || (loading = fetch("/docs-search.json").then((r) => r.json()).then((j) => (index = j)).catch(() => (index = [])));
  const words = (q) => q.toLowerCase().split(/[^a-z0-9']+/).filter(Boolean);

  function search(q) {
    const ws = words(q);
    if (!ws.length || !index) return [];
    const out = [];
    for (const d of index) {
      let score = 0, hit = null;
      const t = d.t.toLowerCase(), de = d.d.toLowerCase();
      let all = true;
      for (const w of ws) {
        let s = 0;
        if (t.includes(w)) s += t.startsWith(w) ? 8 : 5;
        const h = d.h.find((x) => x.t.toLowerCase().includes(w));
        if (h) { s += 3; hit = hit || h; }
        if (de.includes(w)) s += 1;
        if (d.s.toLowerCase().includes(w)) s += 0.5;
        if (!s) { all = false; break; }
        score += s;
      }
      if (all) out.push({ d, score, hit });
    }
    return out.sort((a, b) => b.score - a.score).slice(0, 8);
  }

  function mark(text, ws) {
    const frag = document.createDocumentFragment();
    if (!ws.length) { frag.append(text); return frag; }
    const re = new RegExp("(" + ws.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|") + ")", "ig");
    text.split(re).forEach((part, i) => {
      if (i % 2) { const m = document.createElement("mark"); m.textContent = part; frag.append(m); } else if (part) frag.append(part);
    });
    return frag;
  }

  function setActive(i) {
    active = i;
    rows.forEach((li, n) => {
      const on = n === i;
      li.setAttribute("aria-selected", String(on));
      if (on) { input.setAttribute("aria-activedescendant", li.id); li.scrollIntoView({ block: "nearest" }); }
    });
    if (i < 0) input.removeAttribute("aria-activedescendant");
  }

  function render() {
    const q = input.value.trim();
    list.replaceChildren(); rows = []; active = -1;
    input.removeAttribute("aria-activedescendant");
    const open = q.length > 0;
    side.toggleAttribute("data-searching", open);
    list.hidden = !open;
    input.setAttribute("aria-expanded", String(open));
    if (!open) { if (status) status.textContent = ""; return; }
    const res = search(q), ws = words(q);
    res.forEach((r, n) => {
      const li = document.createElement("li");
      li.id = "docs-r-" + n; li.setAttribute("role", "option"); li.setAttribute("aria-selected", "false");
      const a = document.createElement("a");
      a.href = r.d.u + (r.hit ? "#" + r.hit.i : "");
      a.tabIndex = -1;
      const t = document.createElement("span"); t.className = "dr-t"; t.append(mark(r.d.t, ws));
      const s = document.createElement("span"); s.className = "dr-s"; s.textContent = r.hit ? r.d.s + " / " + r.hit.t : r.d.s;
      if (r.hit) { s.textContent = ""; s.append(r.d.s + " / ", mark(r.hit.t, ws)); }
      const d = document.createElement("span"); d.className = "dr-d"; d.append(mark(r.d.d, ws));
      a.append(t, s, d); li.append(a); list.append(li); rows.push(li);
    });
    if (!res.length) {
      const li = document.createElement("li"); li.className = "dr-none"; li.textContent = index ? "No guides match that. Try fewer words." : "Loading…";
      list.append(li);
    }
    if (status) status.textContent = res.length ? res.length + " results" : "No results";
  }

  input.addEventListener("focus", load, { once: true });
  input.addEventListener("input", async () => { await load(); render(); });
  input.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown") { e.preventDefault(); if (rows.length) setActive((active + 1) % rows.length); }
    else if (e.key === "ArrowUp") { e.preventDefault(); if (rows.length) setActive((active - 1 + rows.length) % rows.length); }
    else if (e.key === "Enter") { const a = rows[active >= 0 ? active : 0]?.querySelector("a"); if (a) { e.preventDefault(); location.href = a.href; } }
    else if (e.key === "Escape") { if (input.value) { e.preventDefault(); input.value = ""; render(); } else input.blur(); }
  });
  form.addEventListener("submit", (e) => e.preventDefault());
  list.addEventListener("pointermove", (e) => { const li = e.target instanceof Element && e.target.closest("[role=option]"); if (li) setActive(rows.indexOf(li)); });
  document.addEventListener("keydown", (e) => {
    if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey) return;
    const el = document.activeElement;
    if (el && (/^(input|textarea|select)$/i.test(el.tagName) || el.isContentEditable)) return;
    e.preventDefault(); input.focus(); input.select();
  });
}

// The nav list is open in the markup (complete without JS); on phones it collapses behind "Browse the docs".
const nav = document.querySelector(".dnav");
if (nav) {
  const mq = matchMedia("(min-width: 900px)");
  const sync = () => { nav.open = mq.matches; };
  sync();
  mq.addEventListener("change", sync);
}
