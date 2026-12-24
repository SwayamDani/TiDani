"""fit.py: fit the router's five weights and budgetK by replaying a question stream through the real router.

    fit.py [--quick] [--no-ext] [--seeds 2] [--confirm-seeds 3] [--budget 120] [--jobs 6] [--stream 1500]

Each candidate (weights, budgetK) is scored by one replay per (org shape, tuning seed) of a MIXED stream
(questions from every domain, shuffled by the seed) through replay.ts' curve mode: the real route(), with
learning, the gate, audits and warm-up. Results are kept per question domain. Then:

  1. coordinate search on  asked_share + 5 * max(0, 0.98 - node_recall)  over all domains;
  2. leave-one-domain-out: the candidate is chosen on the other domains' metrics only, and read on the held-out one;
  3. confirmation of the winner against the defaults on fresh seeds (paired), with the cold-start curve;
  4. a decision (written to LAB_ROOT/fit.json): ship only if held-out and confirmation both agree.
"""
import argparse
import hashlib
import json
import pickle
import subprocess
import sys
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
from threadpoolctl import threadpool_limits

import lab

ROOT, HERE = lab.ROOT, lab.HERE
WORK = ROOT / "fit-work"
CITE_MAX = 0  # --cite-max: an answer cites at most this many holders (0: all)
METRIC = "recall"  # --metric: what the objective and the decision rule score: "recall" (node recall) or "hit" (an asked computer holds a judged passage; what the gate judges)
STEADY = False  # --steady: score the settled route (chosen set, warmth 1, gate never off), not what was served
TAG = ""  # --tag: suffix of the output files
EVALS = ROOT / "fit-evals.jsonl"
SIGNALS = ("util", "desc", "prior", "fileTypes", "latency")
STEP = 0.05
TOP = 14  # weights step 0.05 up to 0.7
K_GRID = (1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 6.0, 8.0)
RECALL_BAR = 0.98
PENALTY = 5.0
MIN_GAIN = 1e-4  # a move must lower the objective by more than this
CONFIRM_BASE = 1000  # confirmation seeds start here, apart from the tuning seeds 0..S-1
LOTTE = ("writing", "recreation", "science", "technology", "lifestyle")


@dataclass(frozen=True)
class Cand:
    w: tuple[float, ...]  # normalised to sum 1, in SIGNALS order
    k: float

    @property
    def key(self) -> str:
        return json.dumps([[round(x, 4) for x in self.w], self.k])

    def options(self) -> dict[str, Any]:
        return {"budgetK": self.k, "weights": dict(zip(SIGNALS, self.w, strict=True))}

    def show(self) -> str:
        return "/".join(f"{x:.2f}" for x in self.w) + f" K={self.k:g}"


def cand_of(raw: list[float], k: float) -> Cand:
    total = sum(raw)
    return Cand(tuple(x / total for x in raw), k)


def node_defaults() -> dict[str, Any]:
    """DEFAULTS as route.ts exports them (read out of node, not copied)."""
    code = "import {DEFAULTS} from './src/route.ts'; console.log(JSON.stringify(DEFAULTS))"
    out = subprocess.run(["node", "--no-warnings", "--input-type=module", "-e", code], check=True, capture_output=True, text=True, cwd=HERE.parent.parent / "cloud/packages/router")
    return json.loads(out.stdout)


class Lab:
    """The data, the org shapes of each seed, and the replays."""

    def __init__(self, ext: bool, stream: int, jobs: int) -> None:
        self.ext, self.stream = ext, stream
        self.data = lab.load_data(ext)
        meta = json.loads((ROOT / "embedded" / ("ext" if ext else "") / "questions.json").read_text())
        doms = np.array([q["domain"] for q in meta["questions"]])
        self.names: list[str] = list(meta.get("domains") or LOTTE)
        if int(doms.max()) >= len(self.names):
            raise SystemExit(f"questions.json has domain {int(doms.max())} but only {len(self.names)} names")
        self.qdom = doms
        f = ROOT / "embedded" / ("ext" if ext else "") / "passages.npy"
        self.fingerprint = hashlib.md5(f"{f.stat().st_size}-{int(f.stat().st_mtime)}".encode()).hexdigest()[:8]
        self.pool = ThreadPoolExecutor(jobs)
        self.shapes: dict[tuple[int, int], dict[str, Any]] = {}
        WORK.mkdir(parents=True, exist_ok=True)

    def shapes_for(self, seed: int, sizes: tuple[int, ...]) -> None:
        """Build (or load) the org shapes of one seed: once, reused by every candidate."""
        todo = tuple(n for n in sizes if (seed, n) not in self.shapes)
        if not todo:
            return
        cache = ROOT / f"fit-shapes-{'ext' if self.ext else 'base'}-{self.fingerprint}-{seed}-{'_'.join(map(str, todo))}.pkl"
        if cache.exists():
            built = pickle.loads(cache.read_bytes())
        else:
            t0 = time.time()
            built = lab.build_shapes(self.data, seed, todo)
            cache.write_bytes(pickle.dumps(built))
            print(f"  built shapes for seed {seed} sizes {todo} in {time.time() - t0:.0f}s", flush=True)
        for n, shape in built.items():
            self.shapes[(seed, n)] = shape

    def replay(self, cand: Cand, seed: int, size: int) -> tuple[dict[str, Any], float]:
        t0 = time.time()
        work = WORK / f"{uuid.uuid4().hex}.json"
        try:
            out = lab.run_curve(self.data, self.shapes[(seed, size)], seed, self.stream, lab.CHECKPOINTS, cand.options(), 1.0, work, per_question=True, cite_max=CITE_MAX, force_warmth=1.0 if STEADY else None)
        finally:
            work.unlink(missing_ok=True)
            work.with_suffix(".out.json").unlink(missing_ok=True)
        return out, time.time() - t0

    def by_domain(self, out: dict[str, Any], size: int) -> dict[str, list[float]]:
        """name -> [asked share, node recall, hit, questions] over one replay's stream."""
        dom = self.qdom[np.array(out["ids"])]
        nan = lambda xs: np.array([np.nan if v is None else v for v in xs], dtype=float)
        k = ("chosenAsked", "chosenNodeRecall", "chosenHit") if STEADY else ("asked", "nodeRecall", "hit")
        asked, rec, hit = np.array(out[k[0]], dtype=float) / size, nan(out[k[1]]), nan(out[k[2]])
        res: dict[str, list[float]] = {}
        for d, name in enumerate(self.names):
            m = dom == d
            if m.any():
                res[name] = [float(asked[m].mean()), float(np.nanmean(rec[m])), float(np.nanmean(hit[m])), int(m.sum())]
        return res

    def run_many(self, jobs: list[tuple[Cand, int, int]]) -> list[tuple[dict[str, Any], float]]:
        return list(self.pool.map(lambda j: self.replay(*j), jobs))


def metrics(rec: dict[str, Any], doms: list[str], sizes: tuple[int, ...]) -> dict[str, Any]:
    """Asked share, node recall, hit over `doms`: per shape the questions' mean, shapes weighted equally, then seeds' mean."""
    per_seed = []
    for seed in rec["per"]:
        rows = []
        for size in sizes:
            cells = [c for d, c in rec["per"][seed][str(size)].items() if d in doms]
            n = sum(c[3] for c in cells)
            if n:
                rows.append([sum(c[i] * c[3] for c in cells) / n for i in range(3)])
        if rows:
            per_seed.append(np.mean(rows, axis=0))
    arr = np.array(per_seed)
    mean = arr.mean(axis=0)
    return {"asked": float(mean[0]), "recall": float(mean[1]), "hit": float(mean[2]), "per_seed": arr.tolist()}


def gate_stats(rec: dict[str, Any], sizes: tuple[int, ...]) -> dict[str, float]:
    """How much of the stream was asked of everyone (audits, or routing off), and the auto-offs per replay."""
    cells = [rec["gate"][s][str(n)] for s in rec["gate"] for n in sizes]
    return {"everyone_share": float(np.mean([c[0] for c in cells])), "auto_offs": float(np.mean([c[1] for c in cells]))}


def objective(m: dict[str, Any]) -> float:
    return m["asked"] + PENALTY * max(0.0, RECALL_BAR - m[METRIC])


def settled(k: float, n: int) -> int:
    return min(n, min(32, max(3, int(np.ceil(k * np.sqrt(n))))))


class Fit:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.sizes = tuple(int(s) for s in args.sizes.split(","))
        self.seeds = list(range(args.seeds))
        self.lab = Lab(args.ext, args.stream, args.jobs)
        self.sig = {"ext": args.ext, "seeds": self.seeds, "stream": args.stream, "sizes": list(self.sizes), "data": self.lab.fingerprint, "cite_max": CITE_MAX, "steady": STEADY, "metric": METRIC}
        self.doms = [n for n in self.lab.names if (self.lab.qdom == self.lab.names.index(n)).any()]
        self.cache: dict[str, dict[str, Any]] = {}
        self.t0 = time.time()
        self.secs: dict[int, list[float]] = {}
        self.route_ms: dict[int, list[float]] = {}
        if EVALS.exists():
            for line in EVALS.read_text().splitlines():
                rec = json.loads(line)
                if rec.get("sig") == self.sig:
                    self.cache[rec["key"]] = rec
            print(f"resumed {len(self.cache)} evaluated candidates from {EVALS}", flush=True)

    # evaluation

    def evaluate(self, cands: list[Cand]) -> list[dict[str, Any]]:
        new = list({c.key: c for c in cands if c.key not in self.cache}.values())
        jobs = [(c, s, n) for c in new for s in self.seeds for n in self.sizes]
        for s in self.seeds:
            self.lab.shapes_for(s, self.sizes)
        results = self.lab.run_many(jobs)
        by: dict[str, dict[str, dict[str, Any]]] = {c.key: {str(s): {} for s in self.seeds} for c in new}
        gate: dict[str, dict[str, dict[str, Any]]] = {c.key: {str(s): {} for s in self.seeds} for c in new}
        for (c, s, n), (out, secs) in zip(jobs, results, strict=True):
            by[c.key][str(s)][str(n)] = self.lab.by_domain(out, n)
            gate[c.key][str(s)][str(n)] = [float(np.mean(out["audited"])), out["autoOffs"]]
            self.secs.setdefault(n, []).append(secs)
            self.route_ms.setdefault(n, []).append(out["ms"])
        for c in new:
            rec = {"sig": self.sig, "key": c.key, "w": dict(zip(SIGNALS, c.w, strict=True)), "k": c.k, "per": by[c.key], "gate": gate[c.key],
                   "secs": {str(n): float(np.mean([r[1] for (cc, _, nn), r in zip(jobs, results, strict=True) if cc.key == c.key and nn == n])) for n in self.sizes}}
            self.cache[c.key] = rec
            with EVALS.open("a") as f:
                f.write(json.dumps(rec) + "\n")
            m = metrics(rec, self.doms, self.sizes)
            print(f"  [{len(self.cache):>3}] {c.show():<34} asked {m['asked']:.3f} recall {m['recall']:.3f} hit {m['hit']:.3f} obj {objective(m):.4f}  ({time.time() - self.t0:.0f}s)", flush=True)
        return [self.cache[c.key] for c in cands]

    def obj(self, c: Cand, doms: list[str] | None = None) -> float:
        return objective(metrics(self.cache[c.key], doms or self.doms, self.sizes))

    # search

    def search(self, defaults: dict[str, Any]) -> tuple[Cand, Cand]:
        raw = [round(defaults["weights"][s] / STEP) for s in SIGNALS]
        base = cand_of([defaults["weights"][s] for s in SIGNALS], float(defaults["budgetK"]))
        table = [cand_of([defaults["weights"][s] for s in SIGNALS], k) for k in K_GRID]
        print("\n== defaults and the budgetK sweep at the default weights ==", flush=True)
        self.evaluate([base, *table])
        floor = len({c.key for c in [base, *table]})
        cap = floor + self.args.budget
        # Start from the best budgetK at the default weights (the defaults themselves when none beats them): a weight
        # search at a K where the gate has shut for good is flat, since every question then goes to everyone.
        start = min(table, key=self.obj)
        if self.obj(start) >= self.obj(base) - MIN_GAIN:
            start = base
        k_at = K_GRID.index(start.k) if start.k in K_GRID else 2
        cur = [*raw, k_at]
        cur_obj = self.obj(start)
        print(f"\n== coordinate search from {start.show()} ({self.args.budget} evaluations on top of those {floor}) ==", flush=True)

        def of(state: list[int]) -> Cand | None:
            w = [x * STEP for x in state[:5]]
            return cand_of(w, K_GRID[state[5]]) if sum(w) > 0 else None

        improved = True
        while improved and len(self.cache) < cap:
            improved = False
            for coord in range(6):
                while len(self.cache) < cap:
                    moves = []
                    for delta in (-1, 1):
                        nxt = list(cur)
                        nxt[coord] += delta
                        hi = TOP if coord < 5 else len(K_GRID) - 1
                        if 0 <= nxt[coord] <= hi and (c := of(nxt)) is not None:
                            moves.append((nxt, c))
                    fresh = [c for _, c in moves if c.key not in self.cache][: cap - len(self.cache)]
                    if fresh:
                        self.evaluate(fresh)
                    scored = [(self.obj(c), nxt) for nxt, c in moves if c.key in self.cache]
                    if not scored:
                        break
                    best_obj, best = min(scored, key=lambda x: x[0])
                    if best_obj < cur_obj - MIN_GAIN:
                        cur, cur_obj, improved = best, best_obj, True
                        print(f"  move -> {of(cur).show()}  obj {cur_obj:.4f}", flush=True)  # type: ignore[union-attr]
                    else:
                        break
        winner = min((cand_of(list(r["w"].values()), r["k"]) for r in self.cache.values()), key=self.obj)
        if self.obj(winner) >= self.obj(base) - 1e-9:
            winner = base
        return base, winner

    # reports

    def sensitivity(self, defaults: dict[str, Any]) -> list[dict[str, Any]]:
        print("\n== budgetK sensitivity at the default weights (mean over shapes " + "/".join(map(str, self.sizes)) + ", all domains) ==")
        head = f"{'K':>4} | " + " ".join(f"{'budget@' + str(n):>9}" for n in self.sizes) + f" | {'asked':>6} {'recall':>6} {'hit':>5} | " + " ".join(f"{('hit@' if METRIC == 'hit' else 'rec@') + str(n):>7}" for n in self.sizes) + " | objective"
        print(head)
        rows, first_ok = [], None
        for k in K_GRID:
            rec = self.cache[cand_of([defaults["weights"][s] for s in SIGNALS], k).key]
            m = metrics(rec, self.doms, self.sizes)
            per = {n: metrics(rec, self.doms, (n,)) for n in self.sizes}
            ok = m[METRIC] >= RECALL_BAR
            g = gate_stats(rec, self.sizes)
            if ok and first_ok is None:
                first_ok = k
            rows.append({"k": k, "asked": m["asked"], "recall": m["recall"], "hit": m["hit"], "recall_by_size": {str(n): per[n]["recall"] for n in self.sizes}, "hit_by_size": {str(n): per[n]["hit"] for n in self.sizes}, "asked_by_size": {str(n): per[n]["asked"] for n in self.sizes}, "objective": objective(m), **g})
            print(f"{k:>4g} | " + " ".join(f"{settled(k, n):>9}" for n in self.sizes) + f" | {m['asked']:>6.3f} {m['recall']:>6.3f} {m['hit']:>5.3f} | " + " ".join(f"{per[n][METRIC]:>7.3f}" for n in self.sizes) + f" | {objective(m):.4f}   {g['everyone_share']:>8.2f} {g['auto_offs']:>9.1f}{'  <- ok' if ok else ''}")
        print(f"smallest K that keeps {'hit' if METRIC == 'hit' else 'node recall'} >= {RECALL_BAR}: {first_ok if first_ok is not None else 'none in the grid'}")
        return rows

    def lodo(self, base: Cand) -> dict[str, Any]:
        print("\n== leave-one-domain-out ==")
        print("NOTE: the held-out domain's questions are still in the stream the router learns from (as in a real org);")
        print("what is held out is the SELECTION. The search path itself used all domains, so the pool is slightly favourable to the fitted side.")
        pool = [cand_of(list(r["w"].values()), r["k"]) for r in self.cache.values()]
        folds, rows = [], []
        print(f"{'held out':<16} | {'fitted (picked without it)':<34} | {'asked':>6} {'recall':>6} {'hit':>5} | defaults: {'asked':>6} {'recall':>6} {'hit':>5}")
        for d in self.doms:
            others = [x for x in self.doms if x != d]
            pick = min(pool, key=lambda c, o=others: self.obj(c, o))
            f = metrics(self.cache[pick.key], [d], self.sizes)
            b = metrics(self.cache[base.key], [d], self.sizes)
            folds.append({"domain": d, "pick": {"w": pick.w, "k": pick.k}, "fitted": {k: f[k] for k in ("asked", "recall", "hit")}, "defaults": {k: b[k] for k in ("asked", "recall", "hit")}})
            rows.append((f, b))
            print(f"{d:<16} | {pick.show():<34} | {f['asked']:>6.3f} {f['recall']:>6.3f} {f['hit']:>5.3f} | {'':9} {b['asked']:>6.3f} {b['recall']:>6.3f} {b['hit']:>5.3f}")
        macro = {side: {k: float(np.mean([r[i][k] for r in rows])) for k in ("asked", "recall", "hit")} for i, side in enumerate(("fitted", "defaults"))}
        print(f"{'macro average':<16} | {'':<34} | {macro['fitted']['asked']:>6.3f} {macro['fitted']['recall']:>6.3f} {macro['fitted']['hit']:>5.3f} | {'':9} {macro['defaults']['asked']:>6.3f} {macro['defaults']['recall']:>6.3f} {macro['defaults']['hit']:>5.3f}")
        return {"folds": folds, "macro": macro}

    def confirm(self, base: Cand, winner: Cand) -> dict[str, Any]:
        seeds = [CONFIRM_BASE + i for i in range(self.args.confirm_seeds)]
        sizes = tuple(sorted({3, *self.sizes}))
        print(f"\n== confirmation on fresh seeds {seeds} (sizes {sizes}; 3 is reported, not scored) ==", flush=True)
        for s in seeds:
            self.lab.shapes_for(s, sizes)
        cands = [("defaults", base), ("winner", winner)]
        jobs = [(c, s, n) for _, c in cands for s in seeds for n in sizes]
        results = self.lab.run_many(jobs)
        runs: dict[str, dict[int, list[dict[str, Any]]]] = {name: {n: [] for n in sizes} for name, _ in cands}
        recs: dict[str, dict[str, Any]] = {name: {"per": {str(s): {} for s in seeds}} for name, _ in cands}
        names = {id(c): name for name, c in cands}
        for (c, s, n), (out, _) in zip(jobs, results, strict=True):
            runs[names[id(c)]][n].append(out)
            recs[names[id(c)]]["per"][str(s)][str(n)] = self.lab.by_domain(out, n)
        scored = {name: metrics(recs[name], self.doms, self.sizes) for name, _ in cands}
        by3 = {name: metrics(recs[name], self.doms, (3,)) for name, _ in cands}
        diff = np.array(scored["winner"]["per_seed"]) - np.array(scored["defaults"]["per_seed"])  # seeds x (asked, recall, hit)
        std = diff.std(axis=0, ddof=1) if len(seeds) > 1 else np.zeros(3)
        mean = diff.mean(axis=0)
        print(f"{'':<9} | {'asked':>6} {'recall':>6} {'hit':>5}  (mean over shapes {self.sizes} and {len(seeds)} seeds)")
        for name, _ in cands:
            print(f"{name:<9} | {scored[name]['asked']:>6.3f} {scored[name]['recall']:>6.3f} {scored[name]['hit']:>5.3f}   size 3: asked {by3[name]['asked']:.3f} recall {by3[name]['recall']:.3f}")
        print(f"paired (winner - defaults) per seed: asked {np.round(diff[:, 0], 4).tolist()} recall {np.round(diff[:, 1], 4).tolist()} hit {np.round(diff[:, 2], 4).tolist()}")
        print(f"  mean +- std: asked {mean[0]:+.4f} +- {std[0]:.4f}, recall {mean[1]:+.4f} +- {std[1]:.4f}, hit {mean[2]:+.4f} +- {std[2]:.4f}")
        gain = -float(mean[0])
        exceeds = gain > 2 * float(std[0])
        print(f"  asked-share improvement {gain:+.4f} {'EXCEEDS' if exceeds else 'does NOT exceed'} 2 std of the paired difference ({2 * std[0]:.4f})")
        for name, c in cands:
            print(f"\n-- cold-start curve, {name} ({c.show()}), mixed stream, confirmation seeds --")
            for n in sizes:
                lab.show(lab.aggregate(runs[name][n], n))
        return {"seeds": seeds, "scored": scored, "size3": by3, "diff_per_seed": diff.tolist(), "mean": mean.tolist(), "std": std.tolist(),
                "asked_improvement": gain, "exceeds_2std": bool(exceeds),
                "curves": {name: {str(n): lab.aggregate(runs[name][n], n) for n in sizes} for name, _ in cands}}

    def run(self) -> None:
        defaults = node_defaults()
        print(f"defaults from route.ts: {json.dumps(defaults)}")
        print(f"domains ({len(self.doms)}): {', '.join(self.doms)}; questions per domain: " + ", ".join(f"{self.lab.names[d]}={int((self.lab.qdom == d).sum())}" for d in range(len(self.lab.names)) if (self.lab.qdom == d).any()))
        print(f"tuning seeds {self.seeds}, shapes {self.sizes}, stream {self.args.stream}, jobs {self.args.jobs}", flush=True)
        base, winner = self.search(defaults)
        sens = self.sensitivity(defaults)

        bm, wm = metrics(self.cache[base.key], self.doms, self.sizes), metrics(self.cache[winner.key], self.doms, self.sizes)
        print(f"\n== tuning result (all domains, {len(self.cache)} candidates) ==")
        for label, c, m in (("defaults", base, bm), ("best", winner, wm)):
            g = gate_stats(self.cache[c.key], self.sizes)
            print(f"{label:<8} {c.show():<34} asked {m['asked']:.3f} recall {m['recall']:.3f} hit {m['hit']:.3f} obj {objective(m):.4f}   asked-everyone {g['everyone_share']:.2f}, auto-offs/replay {g['auto_offs']:.1f}")
        d_obj = np.array([objective({"asked": a[0], METRIC: a[1 if METRIC == "recall" else 2]}) for a in bm["per_seed"]]) - np.array([objective({"asked": a[0], METRIC: a[1 if METRIC == "recall" else 2]}) for a in wm["per_seed"]])
        noise = float(d_obj.std(ddof=1)) if len(d_obj) > 1 else float("nan")
        within = bool(winner.key == base.key or abs(float(d_obj.mean())) < noise)
        print(f"objective gain per tuning seed {np.round(d_obj, 4).tolist()}; mean {d_obj.mean():.4f}, seed-to-seed std {noise:.4f}")
        if winner.key == base.key:
            print("NO candidate beat the defaults: the search found nothing to fit.")
        elif within or len(d_obj) < 2:
            print("The best candidate beats the defaults by LESS than the seed-to-seed std (or there is a single seed): the data is too small/noisy to say the fit means anything.")

        lodo = self.lodo(base)
        conf = self.confirm(base, winner) if winner.key != base.key else None

        reasons = []
        f, b = lodo["macro"]["fitted"], lodo["macro"]["defaults"]
        if winner.key == base.key:
            reasons.append("no candidate beat the defaults on the all-domain objective")
        if METRIC == "recall" and f["recall"] < b["recall"]:
            reasons.append(f"held-out node recall {f['recall']:.4f} < defaults {b['recall']:.4f}")
        if f["hit"] < b["hit"]:
            reasons.append(f"held-out hit {f['hit']:.4f} < defaults {b['hit']:.4f}")
        if not f["asked"] < b["asked"]:
            reasons.append(f"held-out asked share {f['asked']:.4f} is not lower than defaults {b['asked']:.4f}")
        if conf is not None:
            diff = np.array(conf["diff_per_seed"])
            if not (diff[:, 0] < 0).all():
                reasons.append("confirmation seeds disagree in sign on asked share (not lower on every seed)")
            if (METRIC == "recall" and conf["mean"][1] < -1e-9) or conf["mean"][2] < -1e-9:
                reasons.append(f"confirmation node recall/hit fell (recall {conf['mean'][1]:+.4f}, hit {conf['mean'][2]:+.4f})")
            if not conf["exceeds_2std"]:
                reasons.append("confirmation asked-share improvement is within 2 std of the paired difference (noise)")
        ship = not reasons
        print("\n== decision rule ==")
        print("SHIP only if: macro LODO held-out node recall >= defaults AND held-out hit >= defaults AND held-out asked share lower AND the confirmation seeds agree in sign with the asked-share gain exceeding 2 std of the paired difference.")
        if ship:
            print(f"SHIP: weights {dict(zip(SIGNALS, (round(x, 4) for x in winner.w), strict=True))}, budgetK {winner.k:g}")
        else:
            print("DO NOT SHIP, keep the defaults. Reasons:")
            for r in reasons:
                print(f"  - {r}")
        result = {
            "ship": ship, "reasons": reasons, "defaults": defaults,
            "winner": {"weights": dict(zip(SIGNALS, winner.w, strict=True)), "budgetK": winner.k},
            "tuning": {"defaults": bm, "winner": wm, "objective_gain_per_seed": d_obj.tolist(), "seed_std": None if np.isnan(noise) else noise, "within_noise": within, "evaluations": len(self.cache)},
            "sensitivity": sens, "lodo": lodo, "confirmation": conf, "settings": vars(self.args) | {"sig": self.sig},
            "timing": {str(n): {"replay_seconds": float(np.mean(v)), "route_ms_per_question": float(np.mean(self.route_ms[n]))} for n, v in self.secs.items()},
        }
        (ROOT / (f"fit-{TAG}.json" if TAG else "fit.json")).write_text(json.dumps(result, indent=1, default=float))
        print("\nreplay wall seconds (incl. JSON write, with parallel load): " + ", ".join(f"{n}: {np.mean(v):.1f}s" for n, v in sorted(self.secs.items())))
        print(f"wrote {ROOT / (f'fit-{TAG}.json' if TAG else 'fit.json')}; total {time.time() - self.t0:.0f}s")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--ext", action=argparse.BooleanOptionalAction, default=True, help="the larger corpus under embedded/ext/ (default on; --no-ext for the base one)")
    ap.add_argument("--seeds", type=int, default=2, help="tuning seeds: each is a different shard and stream")
    ap.add_argument("--confirm-seeds", type=int, default=3)
    ap.add_argument("--budget", type=int, default=120, help="search evaluations, on top of the defaults and the budgetK sweep")
    ap.add_argument("--jobs", type=int, default=6, help="parallel replays")
    ap.add_argument("--stream", type=int, default=1500)
    ap.add_argument("--sizes", default="15,30,100", help="org shapes scored (3 is added to the confirmation only)")
    ap.add_argument("--cite-max", type=int, default=0, help="an answer cites at most this many of the holders asked (0: all)")
    ap.add_argument("--metric", choices=("recall", "hit"), default="recall", help="what is scored against the 0.98 bar: node recall (the original), or hit, the gate's own measure (an asked computer holds a judged passage)")
    ap.add_argument("--steady", action="store_true", help="score the settled route (chosen set, warmth 1, never switched off) instead of what the gate served")
    ap.add_argument("--tag", default="", help="suffix for fit-evals/fit.json so runs do not mix")
    ap.add_argument("--threads", type=int, default=4, help="BLAS/OpenMP threads of the shard building")
    ap.add_argument("--quick", action="store_true", help="smoke test: sizes 15,30, 1 seed, stream 300, budget 6, 2 confirmation seeds")
    args = ap.parse_args()
    if args.quick:
        args.sizes, args.seeds, args.stream, args.budget, args.confirm_seeds = "15,30", 1, 300, 6, 2
    global CITE_MAX, TAG, EVALS, STEADY, METRIC
    CITE_MAX, TAG, STEADY, METRIC = args.cite_max, args.tag, args.steady, args.metric
    if TAG:
        EVALS = ROOT / f"fit-evals-{TAG}.jsonl"
    limits = threadpool_limits(limits=args.threads)  # noqa: F841 (kept alive)
    Fit(args).run()


if __name__ == "__main__":
    sys.exit(main())
