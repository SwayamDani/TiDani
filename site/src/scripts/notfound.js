// 404 easter egg: clicking the dark computer (or pressing a key) reconnects it with a burst of glow.
const root = document.querySelector("[data-nf]");
const node = root && root.querySelector("[data-nf-node]");
if (root && node) {
  const status = root.querySelector("[data-nf-status]");
  const hint = root.querySelector("[data-nf-hint]");
  if (hint) hint.hidden = false;
  let timer = 0;
  const say = (t) => { if (status) status.textContent = t; };
  const reconnect = () => {
    root.classList.remove("is-back");
    void root.getBoundingClientRect(); // restart the burst if pressed twice
    root.classList.add("is-back");
    say("reconnected. Still no page here, though.");
    clearTimeout(timer);
    timer = setTimeout(() => { root.classList.remove("is-back"); say("signal lost"); }, 4200);
  };
  node.addEventListener("click", reconnect);
  node.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); reconnect(); } });
  addEventListener("keydown", (e) => {
    if (e.metaKey || e.ctrlKey || e.altKey || e.key === "Tab" || e.key === "Enter" || e.key === " ") return;
    const t = e.target;
    if (t instanceof HTMLElement && /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName)) return;
    reconnect();
  });
}
