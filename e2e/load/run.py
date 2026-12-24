"""P0.5 — bring up the stack, seed a load workspace, and run ``load.js`` against it.

The stack is the e2e one (the Workers, the stub LLM and the telemetry stub)
without the real aligners: k6 plays the nodes. One workspace,
``load``, gets ``--users`` members whose tokens the browsers share and
``--aligners`` members who each register one node (a person registers at most
one) with a device key, all scoped to the whole company, so every question fans
out to every node: its nodes connect to NodeDO through the gateway, and its questions
run on UserDO and QueryDO. Each fake node's connect token is signed just before
k6 starts (a token is good once, for 60 s); a node holds its one socket throughout.

The Workers run under
``wrangler dev`` in one container, so the numbers say how the harness and the
objects behave, not how Cloudflare scales. ``--base-url`` points it at a staging
gateway for that.

    cd e2e && uv run python -m load.run --browsers 50 --aligners 20 --duration 120

Needs Docker and k6 (``K6`` names the binary if it is not on PATH). Writes
``.runtime/load/``: ``fixture.json``, ``k6-summary.json``, ``resources.json``
(the Workers' CPU and memory, sampled every 5 s) and
``report.md``. ``E2E_KEEP=1`` leaves the stack up.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import shutil
import subprocess
import threading
from pathlib import Path

import httpx
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from swarm_contracts import node_connect

from tests.conftest import (
    E2E_DIR,
    GATEWAY,
    PASSWORD,
    REAL_LLM,
    RUNTIME,
    STUB_LLM,
    _compose,
    _post,
    _save_logs,
    _wait_for,
    add_member,
    register_node,
    workspace,
)

OUT = RUNTIME / "load"
SCRIPT = Path(__file__).with_name("load.js")
OWNER = "load-owner@e2e.example"
WATCHED = ("workers",)


def _register_member(owner: str, email: str) -> str:
    """A member of the owner's workspace at ZZ; their access token."""
    token = _post("/auth/register", email=email, password=PASSWORD)["token"]
    add_member(owner, email, "user", "ZZ")
    # The gateway reads the workspace fresh: a token from before joining is good in it.
    return token


def seed(users: int, aligners: int) -> tuple[dict, list[Ed25519PrivateKey]]:
    owner = _post("/auth/register", email=OWNER, password=PASSWORD)["token"]
    org = workspace(owner, "Load")

    tokens = [_register_member(owner, f"load-user-{i}@e2e.example") for i in range(users)]
    nodes, keys = [], []
    for i in range(aligners):
        token = _register_member(owner, f"load-node-{i}@e2e.example")
        reg, device = register_node(token, f"load-{i}")
        nodes.append({"name": f"load-{i}", "node_id": reg["node_id"]})
        keys.append(device)
    return {"org": org, "users": tokens, "nodes": nodes}, keys


_UNITS = {"b": 1, "kib": 2**10, "mib": 2**20, "gib": 2**30, "kb": 1e3, "mb": 1e6, "gb": 1e9}


def _bytes(text: str) -> float:
    m = re.fullmatch(r"([\d.]+)\s*([A-Za-z]+)", text.strip())
    return float(m.group(1)) * _UNITS.get(m.group(2).lower(), 1) if m else 0.0


class Sampler(threading.Thread):
    """``docker stats`` for the Workers, every 5 s, until stopped."""

    def __init__(self) -> None:
        super().__init__(daemon=True)
        self.samples: dict[str, list[tuple[float, float]]] = {s: [] for s in WATCHED}
        self._halt = threading.Event()
        ids = {s: _compose("ps", "-q", s).strip() for s in WATCHED}
        self._names = {cid[:12]: s for s, cid in ids.items() if cid}

    def run(self) -> None:
        while not self._halt.wait(5):
            out = subprocess.run(["docker", "stats", "--no-stream", "--format", "{{.ID}} {{.CPUPerc}} {{.MemUsage}}",
                                  *self._names], capture_output=True, text=True, check=False).stdout
            for line in out.splitlines():
                cid, cpu, mem = line.split(" ", 2)
                if (service := self._names.get(cid[:12])) is not None:
                    self.samples[service].append((float(cpu.rstrip("%")), _bytes(mem.split("/")[0])))

    def stop(self) -> dict:
        self._halt.set()
        self.join(10)
        summary = {}
        for service, samples in self.samples.items():
            cpu = [c for c, _ in samples] or [0.0]
            mem = [m for _, m in samples] or [0.0]
            summary[service] = {"cpu_mean_pct": sum(cpu) / len(cpu), "cpu_peak_pct": max(cpu),
                                "mem_peak_mib": max(mem) / 2**20, "samples": len(samples)}
        return summary


def _k6() -> str:
    k6 = os.environ.get("K6") or shutil.which("k6")
    if not k6:
        raise SystemExit("k6 not found: install it (https://grafana.com/docs/k6/latest/set-up/install-k6/) or set K6")
    return k6


def _metric(summary: dict, name: str, stat: str) -> float | None:
    value = summary.get("metrics", {}).get(name, {}).get(stat)
    return float(value) if value is not None else None


def report(args: argparse.Namespace, k6: dict, resources: dict, commit: str) -> str:
    def ms(name: str, stat: str) -> str:
        v = _metric(k6, name, stat)
        return "–" if v is None else f"{v:.0f} ms"

    answers = (_metric(k6, "answer_ok", "passes") or 0) + (_metric(k6, "answer_ok", "fails") or 0)
    ok = _metric(k6, "answer_ok", "value")
    failed = k6.get("metrics", {}).get("answer_failed", {}).get("count", 0)
    lines = [
        (f"Commit `{commit}`, {datetime.date.today().isoformat()}. {args.browsers} browsers, {args.aligners} aligners, "
         f"{args.duration} s, think {args.think_ms} ms, aligner search {args.aligner_ms} ms, stub LLM"
         + ("." if args.base_url == GATEWAY else f", through {args.base_url}.")), "",
        "| Metric | Value |", "|---|---|",
        f"| Answers (failed) | {answers:.0f} ({failed}) |",
        f"| Answers per second | {answers / args.duration:.1f} |",
        f"| Success rate | {'–' if ok is None else f'{ok:.1%}'} |",
        f"| First token p50 / p95 / p99 | {ms('answer_first_token', 'med')} / {ms('answer_first_token', 'p(95)')} / {ms('answer_first_token', 'p(99)')} |",
        f"| Answer p50 / p95 / p99 | {ms('answer_total', 'med')} / {ms('answer_total', 'p(95)')} / {ms('answer_total', 'p(99)')} |",
        f"| Retrievals answered | {k6.get('metrics', {}).get('aligner_retrievals', {}).get('count', 0)} |",
        f"| Aligner sockets dropped | {k6.get('metrics', {}).get('aligner_dropped', {}).get('count', 0)} |",
    ]
    for service, r in resources.items():
        lines.append(f"| {service}: CPU mean / peak, memory peak | {r['cpu_mean_pct']:.0f}% / {r['cpu_peak_pct']:.0f}%, "
                     f"{r['mem_peak_mib']:.0f} MiB |")
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browsers", type=int, default=20)
    parser.add_argument("--aligners", type=int, default=10)
    parser.add_argument("--users", type=int, default=10, help="accounts the browsers share")
    parser.add_argument("--duration", type=int, default=120, help="seconds the browsers keep asking")
    parser.add_argument("--think-ms", type=int, default=1000)
    parser.add_argument("--aligner-ms", type=int, default=50, help="simulated search time per retrieval")
    parser.add_argument("--base-url", default=GATEWAY,
                        help="where the k6 sockets connect: the stack's gateway (default), or a staging one")
    args = parser.parse_args()
    if REAL_LLM:
        raise SystemExit("the load test runs on the stub LLM; unset E2E_LLM")
    k6 = _k6()

    _compose("down", "-v", "--remove-orphans", check=False)
    for f in RUNTIME.glob("*.env"):
        f.unlink()
    OUT.mkdir(parents=True, exist_ok=True)
    _compose("build", "workers", "stub-llm", "stub-telemetry")
    _compose("up", "-d", "stub-llm", "stub-telemetry")
    try:
        _wait_for(lambda: httpx.get(f"{STUB_LLM}/healthz", timeout=5).status_code == 200, "the stub LLM", 60)
        _compose("up", "-d", "--wait", "workers")
        fixture, keys = seed(args.users, args.aligners)
        # Signed now, used within the warm-up: each fake node's one connect token.
        for node, device in zip(fixture["nodes"], keys, strict=True):
            node["token"] = node_connect.sign(device, node_id=node["node_id"], org_id=fixture["org"])
        (OUT / "fixture.json").write_text(json.dumps(fixture), encoding="utf-8")

        sampler = Sampler()
        sampler.start()
        summary_path = OUT / "k6-summary.json"
        result = subprocess.run([
            k6, "run", "--summary-export", str(summary_path),
            "-e", f"FIXTURE={OUT / 'fixture.json'}", "-e", f"BASE_WS={args.base_url.replace('http', 'ws', 1)}",
            "-e", f"BROWSERS={args.browsers}", "-e", f"ALIGNERS={args.aligners}", "-e", f"DURATION_S={args.duration}",
            "-e", f"THINK_MS={args.think_ms}", "-e", f"ALIGNER_MS={args.aligner_ms}", str(SCRIPT),
        ], check=False, cwd=E2E_DIR)
        resources = sampler.stop()
        (OUT / "resources.json").write_text(json.dumps(resources, indent=2), encoding="utf-8")
        commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], capture_output=True, text=True,
                                cwd=E2E_DIR, check=False).stdout.strip()
        text = report(args, json.loads(summary_path.read_text(encoding="utf-8")), resources, commit)
        (OUT / "report.md").write_text(text, encoding="utf-8")
        print("\n" + text)
        if result.returncode != 0:
            raise SystemExit(f"k6 exited with {result.returncode}")
    finally:
        _save_logs()
        if os.environ.get("E2E_KEEP") != "1":
            _compose("down", "-v", "--remove-orphans", check=False)


if __name__ == "__main__":
    main()
