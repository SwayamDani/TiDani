"""lab.py: shard the passages into virtual nodes and score each routing method."""
import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, NamedTuple

import numpy as np
from sklearn.cluster import MiniBatchKMeans
from sklearn.linear_model import LogisticRegression

ROOT = Path(os.environ.get("LAB_ROOT", Path.home() / "swarm-router-lab"))
HERE = Path(__file__).parent
SIZES = (12, 100, 1000)
LAYOUTS = ("topic", "overlap", "mixed")
CODEBOOK = 1024
PROBES = 16  # anchors looked at per question
HISTORY = 1200  # past questions the kNN memory has seen
NEIGHBOURS = 20
TARGET = 0.98
CENTROIDS = 4
COMPUTERS = (3, 15, 30, 100)  # org shapes of the cold-start curve
TOPICS_PER = 4  # topic clusters per computer
COPIED = 0.2  # share of topics also held by a second computer
SCATTERED = 0.15  # share of passages that sit on a random computer (misc files)
FIT_SAMPLE = 60_000  # passages the topic k-means is fitted on
CHECKPOINTS = (1, 50, 200, 1000)


def l2(x: np.ndarray) -> np.ndarray:
    return x / np.maximum(np.linalg.norm(x, axis=-1, keepdims=True), 1e-9)


def shard(p: np.ndarray, size: int, layout: str, r: np.random.Generator) -> list[np.ndarray]:
    """Each node's passages. `topic`: nodes hold a subject; `mixed`: nothing to route on; `overlap`: between, with copies."""
    if layout == "mixed":
        return list(np.array_split(r.permutation(len(p)), size))
    topics = MiniBatchKMeans(size * 3, n_init=1, batch_size=4096, random_state=int(r.integers(1 << 30))).fit_predict(p)
    owner_of = r.integers(0, size, size * 3)
    owner = owner_of[topics]
    nodes = [np.flatnonzero(owner == n) for n in range(size)]
    if layout == "topic":
        return nodes
    moved = r.random(len(p)) < 0.3  # 30% of a node's files are about something else
    owner = np.where(moved, r.integers(0, size, len(p)), owner)
    nodes = [np.flatnonzero(owner == n) for n in range(size)]
    copies = np.flatnonzero(r.random(len(p)) < 0.2)  # and 20% of files sit on a second node too
    for i, n in zip(copies, r.integers(0, size, len(copies)), strict=True):
        nodes[n] = np.append(nodes[n], i)
    return nodes


def centroids(p: np.ndarray, nodes: list[np.ndarray], k: int) -> list[np.ndarray]:
    out = []
    for held in nodes:
        n = min(k, max(1, len(held) // 20))
        if len(held) == 0:
            out.append(np.zeros((1, p.shape[1]), dtype=np.float32))
            continue
        fit = MiniBatchKMeans(n, n_init=1, batch_size=2048, random_state=0).fit(p[held[:20_000]])
        out.append(l2(fit.cluster_centers_).astype(np.float32))
    return out


def anchors_of(chunks: np.ndarray, codebook: np.ndarray) -> np.ndarray:
    return np.concatenate([(chunks[i:i + 4096] @ codebook.T).argmax(1) for i in range(0, len(chunks), 4096)])


def sketch_scores(q: np.ndarray, counts: np.ndarray, codebook: np.ndarray) -> np.ndarray:
    """BM25 with anchors for terms: which nodes hold unusually much near the question's anchors."""
    n = counts.shape[0]
    df = (counts > 0).sum(0)
    idf = np.log(1 + (n - df + 0.5) / (df + 0.5))
    lengths = counts.sum(1, keepdims=True)
    tf = counts / (counts + 1.2 * (0.25 + 0.75 * lengths / max(float(lengths.mean()), 1)))
    sims = q @ codebook.T
    top = np.argsort(-sims, axis=1)[:, :PROBES]
    w = np.exp(np.take_along_axis(sims, top, 1) * 30)
    w = w / w.sum(1, keepdims=True)
    return np.stack([(tf[:, t] * idf[t] * wi).sum(1) for t, wi in zip(top, w, strict=True)])


def probe_scores(q: np.ndarray, p: np.ndarray, nodes: list[np.ndarray]) -> np.ndarray:
    """Upper bound on a tier 1 probe: each node's best passage for the question, on device."""
    sims = q @ p.T
    return np.stack([sims[:, held].max(1) if len(held) else np.full(len(q), -1.0) for held in nodes], axis=1)


def truth_matrix(truth: list[list[int]], nodes: list[np.ndarray]) -> np.ndarray:
    holders: dict[int, list[int]] = {}
    for n, held in enumerate(nodes):
        for i in held:
            holders.setdefault(int(i), []).append(n)
    t = np.zeros((len(truth), len(nodes)), dtype=bool)
    for q, pids in enumerate(truth):
        for pid in pids:
            t[q, holders.get(pid, [])] = True
    return t


def knn_scores(q_new: np.ndarray, q_old: np.ndarray, t_old: np.ndarray) -> np.ndarray:
    sims = q_new @ q_old.T
    top = np.argsort(-sims, axis=1)[:, :NEIGHBOURS]
    w = np.clip(np.take_along_axis(sims, top, 1), 0, None) ** 4
    return np.stack([(t_old[i].astype(float) * wi[:, None]).sum(0) for i, wi in zip(top, w, strict=True)])


def asked_for(scores: np.ndarray, t: np.ndarray, target: float = TARGET) -> tuple[float, float, float]:
    """Nodes to ask per question for `target` of questions to reach a holder; recall at 8; mean rank share."""
    order = np.argsort(-scores, axis=1)
    ranks = np.take_along_axis(t, order, 1).argmax(1)  # where the first holder sits
    return float(np.quantile(ranks + 1, target)), float((ranks < 8).mean()), float(np.median(ranks + 1))


def conformal(cal: np.ndarray, t_cal: np.ndarray, test: np.ndarray, t_test: np.ndarray) -> tuple[float, float]:
    """Pick a score cut on calibration questions, then see what it does on unseen ones: size asked, recall."""
    norm = lambda s: (s - s.mean(1, keepdims=True)) / (s.std(1, keepdims=True) + 1e-9)
    c, s = norm(cal), norm(test)
    best = np.where(t_cal, c, -np.inf).max(1)
    cut = np.quantile(best, 1 - TARGET)
    keep = s >= cut
    return float(keep.sum(1).mean()), float((keep & t_test).any(1).mean())


def baseline(q: np.ndarray, cents: list[np.ndarray], work: Path) -> tuple[np.ndarray, float]:
    work.write_text(json.dumps({"questions": q.tolist(), "nodes": [{"centroids": c.tolist()} for c in cents]}))
    out = work.with_suffix(".out.json")
    subprocess.run(["node", "--no-warnings", str(HERE / "replay.ts"), str(work), str(out)], check=True, cwd=HERE.parent.parent / "cloud/packages/router")
    done = json.loads(out.read_text())
    scores = np.zeros((len(q), len(cents)))
    for i, order in enumerate(done["order"]):
        scores[i, order] = -np.arange(len(order))
    return scores, done["ms"]


def main() -> None:
    e = ROOT / "embedded"
    p, q = np.load(e / "passages.npy"), np.load(e / "questions.npy")
    meta = json.loads((e / "questions.json").read_text())
    dev = np.load(e / "dev.npy")
    r = np.random.default_rng(7)
    book = l2(MiniBatchKMeans(CODEBOOK, n_init=1, batch_size=8192, random_state=1).fit(dev).cluster_centers_).astype(np.float32)
    anchors = anchors_of(p, book)
    order = r.permutation(len(q))
    old, cal, test = order[:HISTORY], order[HISTORY:HISTORY + 600], order[HISTORY + 600:]
    truth = meta["truth"]
    results = []
    for size in SIZES:
        for layout in LAYOUTS:
            t0 = time.time()
            nodes = shard(p, size, layout, r)
            t = truth_matrix(truth, nodes)
            usable = t.any(1)
            cents = centroids(p, nodes, CENTROIDS)
            counts = np.zeros((size, CODEBOOK), dtype=np.float32)
            for n, held in enumerate(nodes):
                counts[n] = np.bincount(anchors[held], minlength=CODEBOOK)
            maxcos = np.stack([(q @ c.T).max(1) for c in cents], axis=1)
            sketch = sketch_scores(q, counts, book)
            knn = np.zeros((len(q), size))
            knn[np.r_[cal, test]] = knn_scores(q[np.r_[cal, test]], q[old], t[old])
            probe = probe_scores(q, p, nodes)
            rank = lambda s, n=size: np.argsort(np.argsort(-s, axis=1), axis=1) / n
            features = np.stack([rank(maxcos), rank(sketch), rank(knn)], axis=2)
            lr = LogisticRegression(max_iter=300)
            X, y = features[cal].reshape(-1, 3), t[cal].reshape(-1)
            lr.fit(X, y)
            combined = lr.predict_log_proba(features.reshape(-1, 3))[:, 1].reshape(len(q), size)
            real, ms = baseline(q[test], cents, ROOT / f"replay-{size}-{layout}.json")
            methods = {
                "random": r.random((len(q), size)), "centroids (max cos)": maxcos, "sketch": sketch, "knn": knn,
                "combined": combined, "probe upper bound": probe,
            }
            row = {"size": size, "layout": layout, "router ms": ms, "held": int(usable[test].sum()), "methods": {}}
            keep = test[usable[test]]
            row["methods"]["real router"] = dict(zip(("asked98", "hit8", "median"), asked_for(real[usable[test]], t[keep]), strict=True))
            for name, s in methods.items():
                a = dict(zip(("asked98", "hit8", "median"), asked_for(s[keep], t[keep]), strict=True))
                a["conformal size"], a["conformal recall"] = conformal(s[cal][usable[cal]], t[cal][usable[cal]], s[keep], t[keep])
                row["methods"][name] = a
            results.append(row)
            (ROOT / "results.json").write_text(json.dumps(results, indent=1))
            print(size, layout, f"{time.time() - t0:.0f}s", {k: (round(v["asked98"]), round(v["hit8"], 3)) for k, v in row["methods"].items()}, flush=True)


class Data(NamedTuple):
    """What the curve needs of an embedded corpus: passages, question embeddings, and truth (passage ids per question)."""
    p: np.ndarray
    q: np.ndarray
    truth: list[list[int]]


def load_data(ext: bool = False) -> Data:
    """The embedded corpus: the base one, or with `ext` the larger one under embedded/ext/."""
    e = ROOT / "embedded" / ("ext" if ext else "")
    need = [e / f for f in ("passages.npy", "questions.npy", "questions.json")]
    missing = [str(f) for f in need if not f.exists()]
    if missing:
        raise SystemExit(f"missing embedded data ({'--ext needs prepare.py to have built it' if ext else 'run prepare.py'}): {', '.join(missing)}")
    return Data(np.load(need[0]), np.load(need[1]), json.loads(need[2].read_text())["truth"])


def shard_mix(p: np.ndarray, size: int, r: np.random.Generator) -> list[np.ndarray]:
    """An org of `size` computers each holding a mix of topics: ~4 each, some copied, some files scattered."""
    topics_n = TOPICS_PER * size
    sample = p[r.choice(len(p), min(len(p), FIT_SAMPLE), replace=False)]
    km = MiniBatchKMeans(topics_n, n_init=1, batch_size=4096, random_state=int(r.integers(1 << 30))).fit(sample)
    topics = km.predict(p)
    owner_of = np.empty(topics_n, dtype=int)
    owner_of[r.permutation(topics_n)] = np.arange(topics_n) % size  # every topic has an owner, evenly
    copy_of = np.where(r.random(topics_n) < COPIED, r.integers(0, size, topics_n), -1)
    owner = owner_of[topics]
    scattered = r.random(len(p)) < SCATTERED
    owner = np.where(scattered, r.integers(0, size, len(p)), owner)
    second = copy_of[topics]
    return [np.flatnonzero((owner == n) | (second == n)) for n in range(size)]


def build_shapes(data: Data, seed: int, sizes: tuple[int, ...] = COMPUTERS) -> dict[int, dict[str, Any]]:
    """Per org size: the computers' profile centroids and, for every question, the computers that hold a truth passage."""
    shapes: dict[int, dict[str, Any]] = {}
    for size in sizes:
        r = np.random.default_rng([seed, size])
        nodes = shard_mix(data.p, size, r)
        t = truth_matrix(data.truth, nodes)
        shapes[size] = {"cents": centroids(data.p, nodes, CENTROIDS), "holders": [np.flatnonzero(row).tolist() for row in t]}
    return shapes


def stream_of(holders: list[list[int]], seed: int, length: int) -> np.ndarray:
    """The question stream: those with a holder, shuffled, the first `length`."""
    usable = np.array([i for i, h in enumerate(holders) if h])
    return np.random.default_rng([seed, 99]).permutation(usable)[:length]


def run_curve(data: Data, shape: dict[str, Any], seed: int, stream: int = 1000, checkpoints: tuple[int, ...] = CHECKPOINTS,
              options: dict[str, Any] | None = None, cite_rate: float = 1.0, work: Path | None = None, per_question: bool = False, cite_max: int = 0, force_warmth: float | None = None) -> dict[str, Any]:
    """Replay one stream through the real router (replay.ts, curve mode); the checkpoints' means and the route ms.
    With `per_question` the result also has `ids` (the stream's question indices) and replay.ts's per-question arrays."""
    ids = stream_of(shape["holders"], seed, stream)
    work = work or ROOT / f"curve-{len(shape['cents'])}-{seed}.json"
    work.write_text(json.dumps({
        "mode": "curve", "questions": data.q[ids].tolist(), "holders": [shape["holders"][i] for i in ids],
        "nodes": [{"centroids": c.tolist()} for c in shape["cents"]], "seed": seed, "checkpoints": list(checkpoints),
        "options": options or {}, "citeRate": cite_rate, "citeMax": cite_max, "forceWarmth": force_warmth, "perQuestion": per_question,
    }))
    out = work.with_suffix(".out.json")
    subprocess.run(["node", "--no-warnings", str(HERE / "replay.ts"), str(work), str(out)], check=True, cwd=HERE.parent.parent / "cloud/packages/router")
    done = json.loads(out.read_text())
    if per_question:
        done["ids"] = ids.tolist()
    return done


def spread(values: list[float | None]) -> dict[str, float | None]:
    xs = [v for v in values if v is not None]
    return {"mean": float(np.mean(xs)), "min": float(min(xs)), "max": float(max(xs))} if xs else {"mean": None, "min": None, "max": None}


def aggregate(runs: list[dict[str, Any]], size: int) -> dict[str, Any]:
    """Seeds together, per checkpoint: mean and min..max of every metric. The old gate asked everyone until 1000 sessions."""
    rows: dict[str, Any] = {}
    for i, c in enumerate(run["c"] for run in runs[0]["checkpoints"]):
        pts = [run["checkpoints"][i] for run in runs]
        row = {kind: {m: spread([pt[kind][m] for pt in pts]) for m in pts[0][kind]} for kind in ("cum", "trail")}
        row.update({k: spread([pt[k] for pt in pts]) for k in ("live", "warmth", "auditShare", "autoOffs", "reOpens")})
        row["old"] = {"asked": float(size), "recall": 1.0} if c <= 1000 else None
        rows[str(c)] = row
    return {"size": size, "seeds": len(runs), "ms": float(np.mean([run["ms"] for run in runs])), "autoOffs": spread([run["autoOffs"] for run in runs]),
            "reOpens": spread([run["reOpens"] for run in runs]), "narrowed200": spread([run["narrowed200"] for run in runs]),
            "perRun": {k: [run[k] for run in runs] for k in ("autoOffs", "reOpens", "narrowed200", "events")}, "checkpoints": rows}


def show(shape: dict[str, Any]) -> None:
    """A compact table: old behaviour against the new curve at each checkpoint."""
    print(f"\n{shape['size']} computers ({shape['seeds']} seeds, mean [min..max]; route {shape['ms']:.2f} ms/question, switch-offs {shape['autoOffs']['mean']:.1f} [{shape['autoOffs']['min']:.0f}..{shape['autoOffs']['max']:.0f}], "
          f"re-opens {shape['reOpens']['mean']:.1f} [{shape['reOpens']['min']:.0f}..{shape['reOpens']['max']:.0f}], questions 200-end served narrowed {shape['narrowed200']['mean']:.2f}; per run switch-offs {shape['perRun']['autoOffs']}, re-opens {shape['perRun']['reOpens']}; events {shape['perRun']['events']})")
    print(f"{'q':>5} | {'old asked':>9} {'recall':>6} | {'asked':>6} {'node rec':>8} {'hit':>5} {'chosen rec':>10} {'chosen hit':>10} | {'t50 asked':>9} {'t50 rec':>7} | {'audited':>7} {'warmth':>6}")
    for c, r in shape["checkpoints"].items():
        cum, tr, old = r["cum"], r["trail"], r["old"]
        print(f"{c:>5} | {(old['asked'] if old else float('nan')):>9.0f} {(old['recall'] if old else float('nan')):>6.2f} | "
              f"{cum['asked']['mean']:>6.1f} {cum['nodeRecall']['mean']:>8.3f} {cum['hit']['mean']:>5.3f} {cum['chosenNodeRecall']['mean']:>10.3f} {cum['chosenHit']['mean']:>10.3f} | "
              f"{tr['asked']['mean']:>9.1f} {tr['nodeRecall']['mean']:>7.3f} | {cum['audited']['mean']:>7.2f} {r['warmth']['mean']:>6.2f}")


def curve(args: argparse.Namespace) -> None:
    """The cold-start curve: per org shape and seed, shard, replay a stream, aggregate across seeds, print and write curve.json."""
    data = load_data(args.ext)
    sizes = tuple(int(s) for s in args.sizes.split(","))
    options = json.loads(args.options) if args.options else None
    runs: dict[int, list[dict[str, Any]]] = {n: [] for n in sizes}
    t0 = time.time()
    for seed in range(args.seeds):
        shapes = build_shapes(data, seed, sizes)
        for n in sizes:
            work = ROOT / (f"curve-{args.tag}-{n}-{seed}.json" if args.tag else f"curve-{n}-{seed}.json")
            runs[n].append(run_curve(data, shapes[n], seed, args.stream, CHECKPOINTS, options, args.cite_rate, work, cite_max=args.cite_max))
            print(f"seed {seed} size {n} done at {time.time() - t0:.0f}s", flush=True)
    result = {"ext": args.ext, "stream": args.stream, "options": options, "shapes": {str(n): aggregate(runs[n], n) for n in sizes}}
    (ROOT / (f"curve-{args.tag}.json" if args.tag else "curve.json")).write_text(json.dumps(result, indent=1))
    for n in sizes:
        show(result["shapes"][str(n)])
    print(f"\n{time.time() - t0:.0f}s")


def cli() -> None:
    if len(sys.argv) < 2 or sys.argv[1] != "curve":
        main()
        return
    ap = argparse.ArgumentParser(prog="lab.py curve")
    ap.add_argument("curve")
    ap.add_argument("--ext", action="store_true", help="the larger corpus under embedded/ext/")
    ap.add_argument("--seeds", type=int, default=3)
    ap.add_argument("--stream", type=int, default=1000)
    ap.add_argument("--sizes", default=",".join(map(str, COMPUTERS)))
    ap.add_argument("--options", help='JSON override of the router options, e.g. \'{"budgetK":3}\'')
    ap.add_argument("--tag", help="write curve-{tag}.json instead of curve.json")
    ap.add_argument("--cite-max", type=int, default=0, help="an answer cites at most this many of the holders asked (0: all of them)")
    ap.add_argument("--cite-rate", type=float, default=1.0, help="chance a holder's citation is made when it is asked")
    curve(ap.parse_args())


if __name__ == "__main__":
    cli()
