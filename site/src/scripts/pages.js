// Inner-page behaviour (pricing, download, privacy, legal, docs). External module (CSP: 'self').
// Everything is progressive: without JS the pages are complete.
// - OS highlight     [data-os] matching the visitor gets .is-you
// - scroll-spy       [data-spy] lists: the link whose heading is in view gets aria-current="location"
// - reading progress [data-progress] adds a bar at the top of the window
// - heading anchors  [data-anchors] headings with an id get a copy-link button
// - callouts         [data-prose] blockquotes starting "Note:" / "Tip:" / "Warning:" get a variant
// - code copy        [data-prose] pre blocks get a Copy button

const reduce = matchMedia("(prefers-reduced-motion: reduce)");

function os() {
  const ua = navigator.userAgent || "";
  const id = /Windows/i.test(ua) ? "windows" : /Mac/i.test(ua) && !/iPhone|iPad/i.test(ua) ? "macos" : /Linux/i.test(ua) && !/Android/i.test(ua) ? "linux" : "";
  const el = id && document.querySelector(`[data-os="${id}"]`);
  if (el) el.classList.add("is-you");
}

function spy() {
  document.querySelectorAll("[data-spy]").forEach((nav) => {
    const links = [...nav.querySelectorAll('a[href^="#"]')];
    const items = links.map((a) => ({ a, t: document.getElementById(decodeURIComponent(a.getAttribute("href").slice(1))) })).filter((x) => x.t);
    if (!items.length) return;
    let ticking = false;
    const update = () => {
      ticking = false;
      const line = innerHeight * 0.28;
      let cur = null;
      for (const it of items) if (it.t.getBoundingClientRect().top <= line) cur = it;
      if (!cur && scrollY < 40) cur = null;
      for (const it of items) {
        const on = it === cur;
        it.a.classList.toggle("is-active", on);
        if (on) it.a.setAttribute("aria-current", "location"); else it.a.removeAttribute("aria-current");
      }
    };
    const tick = () => { if (!ticking) { ticking = true; requestAnimationFrame(update); } };
    addEventListener("scroll", tick, { passive: true });
    addEventListener("resize", tick, { passive: true });
    update();
  });
}

function progress() {
  const host = document.querySelector("[data-progress]");
  if (!host) return;
  const bar = document.createElement("div");
  bar.className = "read-progress";
  bar.setAttribute("aria-hidden", "true");
  document.body.appendChild(bar);
  let ticking = false;
  const update = () => {
    ticking = false;
    const r = host.getBoundingClientRect();
    const total = r.height - innerHeight * 0.6;
    const p = total > 0 ? Math.min(1, Math.max(0, (-r.top + innerHeight * 0.2) / total)) : 0;
    bar.style.setProperty("--p", p.toFixed(4));
    bar.classList.toggle("is-on", r.top < innerHeight * 0.2);
  };
  const tick = () => { if (!ticking) { ticking = true; requestAnimationFrame(update); } };
  addEventListener("scroll", tick, { passive: true });
  addEventListener("resize", tick, { passive: true });
  update();
}

async function writeClipboard(text) {
  try { await navigator.clipboard.writeText(text); return true; } catch {
    const ta = document.createElement("textarea");
    ta.value = text; ta.setAttribute("readonly", ""); ta.className = "sr-only";
    document.body.appendChild(ta); ta.select();
    let ok = false;
    try { ok = document.execCommand("copy"); } catch { /* manual copy */ }
    ta.remove();
    return ok;
  }
}

const NS = "http://www.w3.org/2000/svg";
function svg(d, w = 1.8) {
  const s = document.createElementNS(NS, "svg");
  s.setAttribute("viewBox", "0 0 24 24");
  for (const [k, v] of Object.entries({ fill: "none", stroke: "currentColor", "stroke-width": w, "stroke-linecap": "round", "stroke-linejoin": "round", "aria-hidden": "true" })) s.setAttribute(k, v);
  const p = document.createElementNS(NS, "path");
  p.setAttribute("d", d); s.appendChild(p);
  return s;
}
const LINK = "M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1";
const TICK = "M4 12.5l5 5L20 6.5";
const COPY = "M9 9h10v10H9zM5 15V5h10";

function flash(btn, label, done) {
  const live = btn.querySelector(".sr-only");
  btn.classList.add("is-copied");
  if (live) live.textContent = done;
  setTimeout(() => { btn.classList.remove("is-copied"); if (live) live.textContent = label; }, 1800);
}

function anchors() {
  document.querySelectorAll("[data-anchors]").forEach((host) => {
    host.querySelectorAll("h2[id], h3[id]").forEach((h) => {
      const b = document.createElement("button");
      b.type = "button"; b.className = "anchor-btn";
      b.append(svg(LINK), svg(TICK, 2.2));
      const t = document.createElement("span");
      t.className = "sr-only"; t.textContent = "Copy link to this section";
      b.append(t);
      b.addEventListener("click", async () => {
        const url = new URL(location.href); url.hash = h.id;
        history.replaceState(null, "", url.hash);
        if (await writeClipboard(url.href)) flash(b, "Copy link to this section", "Link copied");
      });
      h.classList.add("has-anchor");
      h.appendChild(b);
    });
  });
}

function prose() {
  document.querySelectorAll("[data-prose]").forEach((host) => {
    host.querySelectorAll("blockquote").forEach((q) => {
      const p = q.querySelector("p");
      const m = p && /^\s*(note|tip|warning|important|caution)\s*:/i.exec(p.textContent || "");
      const kind = m ? m[1].toLowerCase() : "note";
      q.classList.add("callout", kind === "tip" ? "callout--tip" : kind === "warning" || kind === "caution" || kind === "important" ? "callout--warn" : "callout--note");
      if (m && p.firstChild && p.firstChild.nodeType === 3) {
        const tn = p.firstChild;
        const label = document.createElement("strong");
        label.className = "callout-label";
        label.textContent = tn.textContent.slice(0, m[0].length);
        tn.textContent = tn.textContent.slice(m[0].length);
        p.insertBefore(label, tn);
      }
    });
    host.querySelectorAll("pre").forEach((pre) => {
      const wrap = document.createElement("div");
      wrap.className = "codewrap";
      pre.replaceWith(wrap);
      wrap.appendChild(pre);
      const b = document.createElement("button");
      b.type = "button"; b.className = "code-copy";
      b.append(svg(COPY), svg(TICK, 2.2));
      const t = document.createElement("span");
      t.className = "sr-only"; t.textContent = "Copy code";
      b.append(t);
      b.addEventListener("click", async () => { if (await writeClipboard(pre.textContent || "")) flash(b, "Copy code", "Copied"); });
      wrap.appendChild(b);
    });
  });
}

os(); spy(); progress(); anchors(); prose();
void reduce;
