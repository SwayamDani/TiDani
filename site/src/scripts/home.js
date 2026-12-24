// Home page below the hero (src/components/home/*). Everything is progressive: the markup is the
// final frame and the CSS-only demos (levels, teams, sources, FAQ) work without this file.
// - [data-demo]        plays its CSS sequence once each time it comes into view (.is-armed/.is-playing);
//                      [data-replay] inside it, or hovering a [data-replay-hover] demo, plays it again
// - [data-pause=id]    pause button for a looping animation (WCAG 2.2.2); toggles .is-paused on #id
// - [data-levels]      status line + screen-reader hiding for the access-level demo
// - [data-teams]       turns the share switch on once when first seen (unless touched)

const reduce = matchMedia("(prefers-reduced-motion: reduce)").matches;
const io = "IntersectionObserver" in window;
const $$ = (s, r = document) => r.querySelectorAll(s);

function demos() {
  const els = $$("[data-demo]");
  if (reduce || !io || !els.length) return;
  const reset = (el) => { el.classList.remove("is-armed", "is-playing"); void el.offsetWidth; el.classList.add("is-armed"); };
  const play = (el) => { el.classList.add("is-playing"); el._t = performance.now(); };
  const replay = (el) => { reset(el); play(el); };
  const obs = new IntersectionObserver((entries) => {
    for (const e of entries) {
      if (e.isIntersecting) { if (!e.target.classList.contains("is-playing")) play(e.target); }
      else if (e.intersectionRatio === 0) reset(e.target);
    }
  }, { threshold: [0, 0.5] });
  els.forEach((el) => {
    el.classList.add("is-armed");
    obs.observe(el);
    el.querySelectorAll("[data-replay]").forEach((b) => b.addEventListener("click", () => replay(el)));
    if (el.hasAttribute("data-replay-hover")) {
      el.addEventListener("pointerenter", (ev) => {
        if (ev.pointerType === "mouse" && performance.now() - (el._t || 0) > 5000) replay(el);
      });
    }
  });
}

function pauses() {
  if (reduce) return;
  $$("[data-pause]").forEach((b) => {
    const target = document.getElementById(b.getAttribute("data-pause") || "");
    const label = b.querySelector("[data-pause-label]");
    if (!target) return;
    b.hidden = false;
    b.addEventListener("click", () => {
      const on = b.getAttribute("aria-pressed") !== "true";
      b.setAttribute("aria-pressed", String(on));
      target.classList.toggle("is-paused", on);
      if (label) label.textContent = on ? "Play" : "Pause";
    });
  });
}

function levels() {
  $$("[data-levels]").forEach((box) => {
    const order = (box.getAttribute("data-levels-order") || "").split(",");
    const status = box.querySelector("[data-levels-status]");
    const lines = [...box.querySelectorAll("[data-l]")];
    const update = () => {
      const lv = box.querySelector("input:checked")?.value ?? order[0];
      const max = order.indexOf(lv);
      let n = 0;
      for (const li of lines) {
        const shown = order.indexOf(li.getAttribute("data-l")) <= max;
        if (shown) n++;
        li.querySelector(".h-ln-t")?.setAttribute("aria-hidden", String(!shown));
        li.querySelector(".h-ln-x")?.setAttribute("aria-hidden", String(shown));
      }
      if (status) status.textContent = `${n} of ${lines.length} lines at level ${lv}`;
    };
    box.addEventListener("change", update);
    update();
  });
}

function teams() {
  if (reduce || !io) return;
  $$("[data-teams]").forEach((box) => {
    const sw = box.querySelector("[data-teams-switch]");
    if (!sw) return;
    let touched = false;
    sw.addEventListener("pointerdown", () => { touched = true; });
    sw.addEventListener("keydown", () => { touched = true; });
    const obs = new IntersectionObserver((entries) => {
      if (!entries.some((e) => e.isIntersecting)) return;
      obs.disconnect();
      setTimeout(() => { if (!touched && !sw.checked) sw.checked = true; }, 1100);
    }, { threshold: 0.7 });
    obs.observe(box);
  });
}

demos(); pauses(); levels(); teams();
