"""c6.py: C6 cold-start routing experiment (arms A..E) on the router lab's data.

    c6.py texts                      # write c6-texts.jsonl / c6-questions.jsonl (passage text in embedding order, ext set)
    c6.py run --sizes 12,100,1000 --seeds 2 --terms gate [--tag T]

The Bloom filters come from bloom-export (the node's own tokenizer, Bloom and filter rules), not from a re-implementation.
Results go to LAB_ROOT/c6-*.
"""
import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import numpy as np

import lab
import prepare

ROOT = lab.ROOT
HERE = Path(__file__).parent
BIN = ROOT / "c6-target/release/bloom-export"
ARMS = ("A", "A+", "B", "C", "D", "E")


def passage_texts() -> list[str]:
    """Passage text in the row order of embedded/ext/passages.npy (prepare.py's own sampling code)."""
    out: list[str] = []
    samples = []
    for d, domain in enumerate(prepare.DOMAINS):
        s = prepare.sample_lotte(domain)
        out += [s.test[p] for p in s.pids]
        samples.append((s, d, domain))
    base = json.loads((ROOT / "embedded/questions.json").read_text(encoding="utf-8"))
    search_texts: list[set[str]] = [set() for _ in prepare.DOMAINS]
    for q in base["questions"]:
        search_texts[q["domain"]].add(q["text"].strip())
    start = 0
    for s, d, domain in samples:
        plan = prepare.plan_forum(domain, d, s, start, search_texts[d])
        start += len(s.pids)
        out += plan.extra_texts
    for name in prepare.BEIR_NAMES:
        out += prepare.plan_beir(name).passages
    return out


def write_texts() -> None:
    texts = passage_texts()
    rows = np.load(ROOT / "embedded/ext/passages.npy", mmap_mode="r").shape[0]
    if len(texts) != rows:
        raise SystemExit(f"text rows {len(texts)} != passage vectors {rows}")
    (ROOT / "c6-texts.jsonl").write_text("".join(json.dumps(t.replace("\n", " "), ensure_ascii=False) + "\n" for t in texts), encoding="utf-8")
    qs = json.loads((ROOT / "embedded/ext/questions.json").read_text(encoding="utf-8"))["questions"]
    (ROOT / "c6-questions.jsonl").write_text("".join(json.dumps(q["text"].replace("\n", " "), ensure_ascii=False) + "\n" for q in qs), encoding="utf-8")
    print(len(texts), "passages", len(qs), "questions")


def shape_with_nodes(data: lab.Data, seed: int, size: int) -> dict[str, Any]:
    """lab.build_shapes for one size, but keeping the computers' passage ids (same rng, same computers)."""
    r = np.random.default_rng([seed, size])
    nodes = lab.shard_mix(data.p, size, r)
    t = lab.truth_matrix(data.truth, nodes)
    return {"nodes": [n.tolist() for n in nodes], "cents": lab.centroids(data.p, nodes, lab.CENTROIDS), "holders": [np.flatnonzero(row).tolist() for row in t]}


def export(shape: dict[str, Any], size: int, seed: int, terms: str, dump: int = 0) -> dict[str, Any]:
    nodes_f = ROOT / f"c6-nodes-{size}-{seed}.json"
    nodes_f.write_text(json.dumps(shape["nodes"]))
    out = ROOT / f"c6-bloom-{terms}-{size}-{seed}.json"
    cmd = [str(BIN), str(ROOT / "c6-texts.jsonl"), str(nodes_f), str(ROOT / "c6-questions.jsonl"), str(out), "--terms", terms]
    if dump:
        cmd += ["--dump-filters", str(dump)]
    done = subprocess.run(cmd, check=True, capture_output=True, text=True)
    print("  bloom-export", done.stdout.strip(), flush=True)
    return json.loads(out.read_text())


def run(args: argparse.Namespace) -> None:
    data = lab.load_data(True)
    sizes = [int(s) for s in args.sizes.split(",")]
    arms = args.arms.split(",")
    tag = args.tag or f"c6-{args.terms}"
    results: dict[str, Any] = {"terms": args.terms, "arms": arms, "armOptions": json.loads(args.arm_options) if args.arm_options else {}, "sizes": {}}
    t0 = time.time()
    for size in sizes:
        runs: dict[str, list[dict[str, Any]]] = {a: [] for a in arms}
        filt = []
        for seed in range(args.seeds):
            shape = shape_with_nodes(data, seed, size)
            bl = export(shape, size, seed, args.terms)
            filt.append(bl["filter"])
            ids = lab.stream_of(shape["holders"], seed, args.stream)
            lane = [bl["questions"][i] for i in ids]
            for arm in arms:
                work = ROOT / f"{tag}-{arm}-{size}-{seed}.json"
                work.write_text(json.dumps({
                    "mode": "curve", "questions": data.q[ids].tolist(), "holders": [shape["holders"][i] for i in ids],
                    "nodes": [{"centroids": c.tolist()} for c in shape["cents"]], "seed": seed, "checkpoints": list(lab.CHECKPOINTS),
                    "options": {}, "citeRate": 1.0, "citeMax": args.cite_max, "arm": arm, "lane": lane, "armOptions": results["armOptions"],
                }))
                out = work.with_suffix(".out.json")
                subprocess.run(["node", "--no-warnings", str(HERE / "replay.ts"), str(work), str(out)], check=True, cwd=HERE.parent.parent / "cloud/packages/router")
                runs[arm].append(json.loads(out.read_text()))
                work.unlink()
                print(f"size {size} seed {seed} arm {arm} done at {time.time() - t0:.0f}s", flush=True)
            del shape, bl
        results["sizes"][str(size)] = {"filter": filt, "arms": {a: lab.aggregate(runs[a], size) for a in arms}}
        (ROOT / f"{tag}.json").write_text(json.dumps(results, indent=1))
    print(f"{time.time() - t0:.0f}s")


def cli() -> None:
    if len(sys.argv) > 1 and sys.argv[1] == "texts":
        write_texts()
        return
    ap = argparse.ArgumentParser(prog="c6.py run")
    ap.add_argument("run")
    ap.add_argument("--sizes", default="12,100,1000")
    ap.add_argument("--seeds", type=int, default=2)
    ap.add_argument("--stream", type=int, default=1000)
    ap.add_argument("--cite-max", type=int, default=2)
    ap.add_argument("--terms", default="gate", choices=["gate", "words"])
    ap.add_argument("--arms", default=",".join(ARMS))
    ap.add_argument("--arm-options", help='JSON, e.g. \'{"budgetK":3,"maxBudget":32,"idfCut":0.25}\'')
    ap.add_argument("--tag")
    run(ap.parse_args())


if __name__ == "__main__":
    os.chdir(HERE)
    cli()
