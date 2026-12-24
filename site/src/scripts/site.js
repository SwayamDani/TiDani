// Site-wide behaviour, bundled by Astro as an external module (CSP: script-src 'self').
// Everything here is progressive: without JS the page shows its final state.
// - mobile menu        #menu-btn / #site-nav
// - header             .site-header gets .is-scrolled; [data-header-dark] sections keep it dark
// - reveal             .reveal -> .is-in when scrolled into view; [data-stagger] children get --reveal-delay
// - glow cards         .glow-card gets --gx/--gy (pointer position)
// - magnetic           [data-magnetic] gets --mag-x/--mag-y
// - copy               [data-copy] buttons copy the text of their target
// - play when visible  [data-play] gets .is-offscreen while out of view (pauses its CSS animations)

const root = document.documentElement;
const reduce = matchMedia("(prefers-reduced-motion: reduce)");
const finePointer = matchMedia("(hover: hover) and (pointer: fine)");
const io = "IntersectionObserver" in window;

function menu() {
  const b = document.getElementById("menu-btn");
  if (!b) return;
  const set = (open) => b.setAttribute("aria-expanded", String(open));
  b.addEventListener("click", () => set(b.getAttribute("aria-expanded") !== "true"));
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && b.getAttribute("aria-expanded") === "true") { set(false); b.focus(); }
  });
}

function header() {
  const h = document.querySelector(".site-header");
  if (!h) return;
  let ticking = false;
  const update = () => { ticking = false; h.classList.toggle("is-scrolled", scrollY > 8); };
  addEventListener("scroll", () => { if (!ticking) { ticking = true; requestAnimationFrame(update); } }, { passive: true });
  update();
  // Dark tone while a [data-header-dark] section sits under the header.
  const darks = document.querySelectorAll("[data-header-dark]");
  if (!darks.length || !io || !h.hasAttribute("data-tone")) return;
  const under = new Set();
  const obs = new IntersectionObserver((entries) => {
    for (const e of entries) e.isIntersecting ? under.add(e.target) : under.delete(e.target);
    h.setAttribute("data-tone", under.size ? "dark" : "page");
  }, { rootMargin: `0px 0px -${Math.max(innerHeight - 72, 0)}px 0px` });
  darks.forEach((d) => obs.observe(d));
}

function reveal() {
  document.querySelectorAll("[data-stagger]").forEach((p) => {
    const step = Number(p.getAttribute("data-stagger")) || 80;
    p.querySelectorAll(":scope > .reveal, :scope > * > .reveal").forEach((el, i) => el.style.setProperty("--reveal-delay", `${i * step}ms`));
  });
  document.querySelectorAll("[data-reveal-delay]").forEach((el) => el.style.setProperty("--reveal-delay", `${Number(el.getAttribute("data-reveal-delay")) || 0}ms`));
  const els = document.querySelectorAll(".reveal");
  if (!io || reduce.matches) { els.forEach((el) => el.classList.add("is-in")); return; }
  const obs = new IntersectionObserver((entries) => {
    for (const e of entries) if (e.isIntersecting) { e.target.classList.add("is-in"); obs.unobserve(e.target); }
  }, { rootMargin: "0px 0px -8% 0px", threshold: 0.12 });
  els.forEach((el) => obs.observe(el));
}

function glow() {
  if (!finePointer.matches) return;
  document.addEventListener("pointermove", (e) => {
    const c = e.target instanceof Element ? e.target.closest(".glow-card") : null;
    if (!c) return;
    const r = c.getBoundingClientRect();
    c.style.setProperty("--gx", `${e.clientX - r.left}px`);
    c.style.setProperty("--gy", `${e.clientY - r.top}px`);
  }, { passive: true });
}

function magnetic() {
  if (!finePointer.matches || reduce.matches) return;
  document.querySelectorAll("[data-magnetic]").forEach((el) => {
    const strength = Number(el.getAttribute("data-magnetic")) || 0.22;
    el.addEventListener("pointermove", (e) => {
      const r = el.getBoundingClientRect();
      el.classList.add("is-magnet");
      el.style.setProperty("--mag-x", `${((e.clientX - r.left) / r.width - 0.5) * r.width * strength}px`);
      el.style.setProperty("--mag-y", `${((e.clientY - r.top) / r.height - 0.5) * r.height * strength}px`);
    });
    el.addEventListener("pointerleave", () => {
      el.classList.remove("is-magnet");
      el.style.setProperty("--mag-x", "0px");
      el.style.setProperty("--mag-y", "0px");
    });
  });
}

function copy() {
  document.querySelectorAll("[data-copy]").forEach((b) => {
    b.hidden = false;
    const status = b.querySelector("[data-copy-status]");
    b.addEventListener("click", async () => {
      const target = document.getElementById(b.getAttribute("data-copy") || "");
      if (!target) return;
      const text = target.textContent ?? "";
      try { await navigator.clipboard.writeText(text); } catch {
        const sel = getSelection(), range = document.createRange();
        range.selectNodeContents(target); sel?.removeAllRanges(); sel?.addRange(range);
        try { document.execCommand("copy"); } catch { /* text stays selected for manual copy */ }
      }
      b.classList.add("is-copied");
      if (status) status.textContent = "Copied";
      setTimeout(() => { b.classList.remove("is-copied"); if (status) status.textContent = ""; }, 1800);
    });
  });
}

function playWhenVisible() {
  const els = document.querySelectorAll("[data-play]");
  if (!io || !els.length) return;
  const obs = new IntersectionObserver((entries) => {
    for (const e of entries) e.target.classList.toggle("is-offscreen", !e.isIntersecting);
  }, { rootMargin: "120px 0px" });
  els.forEach((el) => obs.observe(el));
}

menu(); header(); reveal(); glow(); magnetic(); copy(); playWhenVisible();
root.classList.add("js-ready");
