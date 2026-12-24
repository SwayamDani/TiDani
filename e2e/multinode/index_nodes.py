"""index_nodes.py name...: register each node, index it alone, then stop it.

One at a time because three together indexed slower than one alone, and stopped because an
aligner holds about 2.4 GB after indexing but needs about 900 MB after a restart. A node
already indexed is skipped.

The Rust node indexes its corpus itself: done when its /health says it is
ready and its ledger has seen every corpus file (or has held still for two minutes). Several
at once with FLEET_INDEX_PARALLEL=n; with FLEET_CPUS unset each may use every core.
"""
import json
import os
import sys
import time

from fleet import (
    ROOT,
    Api,
    alive,
    corpus_dir,
    health,
    memory,
    now,
    over_limit,
    prepare_node,
    rss_mb,
    save,
    start_node,
    stop_and_wait,
)


def rust_progress(name: str, state: dict, files: int, seen: dict) -> dict | None:
    """The finished node's numbers, or None while it is still indexing."""
    h = health(name, state)
    if h is None:
        return None
    ledger = h.get("ledger") or {}
    total = sum(ledger.get(k, 0) for k in ("indexed", "skipped", "failed"))
    if total != seen.get("total"):
        seen.update(total=total, since=time.time())
    ready = h.get("phase") == "ready" and h.get("classifications_synced")
    if ready and (total >= files or (total and time.time() - seen["since"] > 120)):
        return {"chunks": h.get("chunk_count"), "files": files, "ledger": ledger}
    return None


def index_rust(a: Api, names: list[str], key: list[dict]) -> None:
    start = memory()
    done = a.s.setdefault("indexed_rust", {})
    todo = [n for n in names if n not in done]
    width = int(os.environ.get("FLEET_INDEX_PARALLEL", "1"))
    running: dict[str, tuple[float, int, dict]] = {}
    peak: dict[str, int] = {}
    while todo or running:
        while todo and len(running) < width:
            n = todo.pop(0)
            prepare_node(a, n, key)
            files = sum(1 for p in corpus_dir(n).rglob("*") if p.is_file())
            start_node(n, a.s)
            running[n] = (time.time(), files, {})
        time.sleep(10)
        for n, (t0, files, seen) in list(running.items()):
            peak[n] = max(peak.get(n, 0), rss_mb(n) or 0)
            if not alive(n):
                raise SystemExit(f"{n} died while indexing: see {ROOT / 'logs' / (n + '.log')}")
            if over_limit(start):
                for m in running:
                    stop_and_wait(m)
                raise SystemExit(f"resource limit reached indexing {sorted(running)}: {memory()}")
            if time.time() - t0 > 3000:
                stop_and_wait(n)
                raise SystemExit(f"{n} did not finish indexing in 50 minutes")
            r = rust_progress(n, a.s, files, seen)
            if r is not None:
                done[n] = {"seconds": round(time.time() - t0), **r, "peak_rss_mb": peak[n], "at": now()}
                save(a.s)
                print(now(), n, done[n], flush=True)
                stop_and_wait(n)
                del running[n]


def main() -> None:
    a = Api()
    (ROOT / "logs").mkdir(exist_ok=True)
    index_rust(a, sys.argv[1:], json.loads((ROOT / "data/answer-key.json").read_text()))


if __name__ == "__main__":
    main()
