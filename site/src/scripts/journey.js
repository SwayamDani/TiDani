// Controller for HeroJourney.astro. One clock (rAF) drives class flags on the figure (CSS does the
// look) and moves the pulses / passage chips along the SVG paths. Pauses on the button, when
// offscreen or when the tab is hidden; does nothing under prefers-reduced-motion (the markup is
// already the final frame).

const fig = document.querySelector("[data-journey]");
const reduce = matchMedia("(prefers-reduced-motion: reduce)");

if (fig && !reduce.matches) init(fig);

function init(fig) {
  const QUESTION = fig.querySelector(".j-q")?.textContent ?? "";
  const typed = fig.querySelector(".j-typed");
  const words = [...fig.querySelectorAll(".w")];
  const caps = [...fig.querySelectorAll(".j-caps li")];
  const ctrl = fig.querySelector("[data-journey-ctrl]");
  const toggle = fig.querySelector("[data-journey-toggle]");
  const replay = fig.querySelector("[data-journey-replay]");
  const nets = [...fig.querySelectorAll(".j-net")];
  const FLAGS = ["f-typing", "f-sent", "f-hub", "f-search", "f-scan", "f-match", "f-travel", "f-compose", "f-answer", "f-sources", "f-done", "f-out"];
  const LOOP = 13000;
  const ease = (p) => (p < 0.5 ? 4 * p * p * p : 1 - Math.pow(-2 * p + 2, 3) / 2);

  let variant = "a", t = 0, last = 0, raf = 0, events = [], flights = [];
  let userPaused = false, hiddenPaused = false, net = null;

  const flag = (f, on = true) => fig.classList.toggle(f, on);
  const pickNet = () => nets.find((n) => n.getClientRects().length) ?? nets[0];
  const step = (n, dur) => caps.forEach((li, i) => {
    li.classList.toggle("is-on", i === n - 1);
    li.classList.toggle("is-done", i < n - 1);
    if (i === n - 1) li.style.setProperty("--cap-dur", `${dur}ms`);
  });

  function path(i) {
    const p = net.querySelector(`[data-path="${i}"]`);
    if (!p._len) p._len = p.getTotalLength();
    return p;
  }
  // Move an element (or a pulse's trail of circles) along link i between t0 and t0+dur.
  function fly(i, el, t0, dur, rev, trail) {
    flights.push({ i, el, t0, dur, rev, trail, parts: trail ? [...el.children] : null });
  }
  function drawFlights() {
    for (const f of flights) {
      const p = (t - f.t0) / f.dur;
      if (p < 0 || p > 1.15) { if (f.shown) { f.el.setAttribute("opacity", "0"); f.shown = false; } continue; }
      const pa = path(f.i), len = pa._len;
      const at = (q) => { q = Math.min(Math.max(q, 0), 1); const pt = pa.getPointAtLength(len * (f.rev ? 1 - q : q)); return `translate(${pt.x.toFixed(1)} ${pt.y.toFixed(1)})`; };
      const e = ease(Math.min(p, 1));
      // trails fade after arrival; chips fade as they reach the hub
      const o = f.parts ? (p > 1 ? Math.max(0, 1 - (p - 1) / 0.15) : 1) : (p > 0.86 ? Math.max(0, (1 - p) / 0.14) : Math.min(1, p / 0.08));
      f.el.setAttribute("opacity", o.toFixed(2));
      f.shown = true;
      if (f.parts) f.parts.forEach((c, k) => { c.setAttribute("transform", at(e - k * 0.07)); c.setAttribute("opacity", String(1 - k * 0.24)); });
      else f.el.setAttribute("transform", at(e));
    }
  }

  function schedule() {
    events = []; flights = [];
    const at = (ms, fn) => events.push({ ms, fn });
    const b = variant === "b";
    net = pickNet();
    const pulse = (i) => net.querySelector(`[data-pulse="${i}"]`);
    const chip = (n) => net.querySelector(`[data-chip="${n}"]`);

    at(0, () => { FLAGS.forEach((f) => flag(f, false)); fig.classList.toggle("v-b", b); words.forEach((w) => w.classList.remove("on")); if (typed) typed.textContent = ""; step(1, 2600); });
    // 1 You ask: the question types itself
    at(350, () => flag("f-typing"));
    [...QUESTION].forEach((_, k) => at(400 + k * 52, () => { if (typed) typed.textContent = QUESTION.slice(0, k + 1); }));
    at(2100, () => { flag("f-typing", false); if (typed) typed.textContent = ""; flag("f-sent"); flag("f-hub"); pulse(0).classList.remove("is-answer"); });
    fly(0, pulse(0), 2100, 520, false, true);
    // 2 The computers search their own files
    at(2600, () => { step(2, 2400); flag("f-search"); });
    [1, 2, 3].forEach((i, k) => { if (!(b && i === 3)) fly(i, pulse(i), 2600 + k * 90, 820, false, true); });
    at(3400, () => flag("f-scan"));
    at(4600, () => flag("f-match"));
    // 3 Only matching passages travel back, encrypted
    at(5000, () => { step(3, 2300); flag("f-travel"); });
    fly(1, chip(1), 5000, 1500, true, false);
    fly(2, chip(2), 5450, 1050, true, false);
    at(6500, () => flag("f-compose"));
    // 4 The answer streams in with its sources
    at(7300, () => { step(4, 5300); flag("f-answer"); pulse(0).classList.add("is-answer"); });
    fly(0, pulse(0), 7300, 480, true, true);
    words.forEach((w, k) => at(7700 + k * 110, () => w.classList.add("on")));
    at(7800 + words.length * 110, () => flag("f-sources"));
    at(8400 + words.length * 110, () => flag("f-done"));
    at(LOOP - 500, () => flag("f-out"));
    events.sort((x, y) => x.ms - y.ms);
  }

  let next = 0;
  function frame(now) {
    raf = requestAnimationFrame(frame);
    const dt = Math.min(now - (last || now), 64); last = now;
    t += dt;
    while (next < events.length && events[next].ms <= t) events[next++].fn();
    drawFlights();
    if (t >= LOOP) { variant = variant === "a" ? "b" : "a"; restart(); }
  }
  function restart() { t = 0; next = 0; schedule(); }
  function play() { if (raf || userPaused || hiddenPaused) return; last = 0; fig.classList.remove("is-paused"); raf = requestAnimationFrame(frame); }
  function stop() { cancelAnimationFrame(raf); raf = 0; fig.classList.add("is-paused"); }
  function setUserPaused(p) {
    userPaused = p;
    toggle.setAttribute("aria-label", p ? "Play animation" : "Pause animation");
    toggle.classList.toggle("is-play", p);
    p ? stop() : play();
  }

  fig.classList.add("is-anim");
  if (ctrl) ctrl.hidden = false;
  toggle?.addEventListener("click", () => setUserPaused(!userPaused));
  replay?.addEventListener("click", () => { variant = "a"; flights.forEach((f) => f.el.setAttribute("opacity", "0")); restart(); if (userPaused) setUserPaused(false); });
  const visible = () => {
    const offscreen = fig._off || document.hidden;
    if (offscreen === hiddenPaused) return;
    hiddenPaused = offscreen;
    offscreen ? stop() : play();
  };
  if ("IntersectionObserver" in window) new IntersectionObserver(([e]) => { fig._off = !e.isIntersecting; visible(); }).observe(fig);
  document.addEventListener("visibilitychange", visible);
  // Layout switch (phone <-> wide): restart on the other SVG.
  matchMedia("(max-width: 639px)").addEventListener("change", () => { flights.forEach((f) => f.el.setAttribute("opacity", "0")); restart(); });
  reduce.addEventListener("change", () => { if (reduce.matches) { stop(); fig.classList.remove("is-anim", ...FLAGS); fig.classList.add("v-b"); if (ctrl) ctrl.hidden = true; words.forEach((w) => w.classList.add("on")); } });

  restart();
  play();
}
