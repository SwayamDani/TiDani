// Loaded synchronously in <head> (external, so the CSP needs no hash). Marks that JS runs, so
// CSS may hide content that site.js animates in. If site.js has not started within 3 s
// (blocked, failed), the flag is removed again and everything shows in its final state.
(function (d) {
  d.classList.add("js");
  setTimeout(function () { if (!d.classList.contains("js-ready")) d.classList.remove("js"); }, 3000);
})(document.documentElement);
