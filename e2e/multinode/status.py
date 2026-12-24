"""status.py [stage]: a live, read-only view of the fleet and the test run. Ctrl+C to stop."""
import json
import os
import sys
import time

import psutil
from fleet import ROOT, alive, health, load, memory, rss_mb


def panel(stage: str | None) -> str:
    out = [f"{time.strftime('%H:%M:%S')}  cpu {psutil.cpu_percent():.0f}%  {memory()}", "", "nodes"]
    state = load()
    for n in state["nodes"]:
        log = ROOT / "logs" / f"{n}.log"
        last = log.read_text(errors="replace").strip().splitlines()[-1:] if log.exists() else []
        if alive(n):  # its log is mostly the relay's; /health says more
            h = health(n, state) or {}
            last = [f"{h.get('phase')} chunks={h.get('chunk_count')} ledger={h.get('ledger')} relay={h.get('relay_auth')}"]
        out.append(f"  {n:<16} {'up' if alive(n) else 'stopped':<8} {rss_mb(n) or '-':>6} MB  {(last or [''])[0][:70]}")
    results = ROOT / "results"
    stages = sorted(results.iterdir(), key=lambda p: p.stat().st_mtime) if results.exists() else []
    chosen = results / stage if stage else (stages[-1] if stages else None)
    if chosen is None or not chosen.exists():
        return "\n".join([*out, "", "no test results yet"])
    asked = sum(sum(1 for _ in p.open()) for p in chosen.glob("*.jsonl") if p.name != "verdicts.jsonl")
    out += ["", f"stage {chosen.name}: {asked} questions"]
    v = chosen / "verdicts.jsonl"
    if v.exists():
        rows = [json.loads(line) for line in v.open()]
        counts = {s: sum(r["status"] == s for r in rows) for s in ("PASS", "FAIL", "NOT RUN")}
        out.append(f"  {counts}")
        out += [f"  {r['status']:<7} {r['test']} {r['name']:<26} {r['detail'][:80]}" for r in rows[-20:]]
    return "\n".join(out)


def main() -> None:
    stage = sys.argv[1] if len(sys.argv) > 1 else None
    while True:
        os.system("cls" if os.name == "nt" else "clear")
        print(panel(stage), flush=True)
        time.sleep(5)


if __name__ == "__main__":
    main()
