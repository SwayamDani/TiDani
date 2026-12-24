"""Accounts, nodes, aligner processes and questions for the multi-node test (README.md).

Secrets live only in <FLEET_ROOT>/run/ (0600). Nothing here prints a token, password or
device key: errors show the status and the server's `detail` only.
"""
from __future__ import annotations

import asyncio
import base64
import json
import os
import secrets
import subprocess
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path

import httpx
import psutil
import websockets
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

API = os.environ.get("FLEET_API", "https://api-staging.example.com").rstrip("/")
if "staging" not in API and os.environ.get("FLEET_ALLOW_NON_STAGING") != "1":
    raise SystemExit(f"{API} is not staging: this test creates accounts and workspaces, and must never run on production")
WS = API.replace("https://", "wss://").replace("http://", "ws://")
ROOT = Path(os.environ.get("FLEET_ROOT", Path.home() / "swarm-fleet"))
RUN = ROOT / "run"
STATE = RUN / "state.json"
NODES = ROOT / "nodes"
REPO = Path(__file__).resolve().parents[2]
BASE_PORT = 18100
# Each process runs the Rust node, `aligner` from node/crates/aligner. The binary is
# FLEET_RUST_BIN; its model directory FLEET_RUST_MODEL, else the binary's own (`model/` beside it).
RUST_BIN = Path(os.environ.get("FLEET_RUST_BIN", ROOT / "rust/aligner"))
RUST_MODEL = os.environ.get("FLEET_RUST_MODEL", "")
# The agent's handoff line (node/crates/secrets, handoff.rs): the node reads it from stdin.
HANDOFF = "tidani-secrets/1"
TOKEN_REUSE_S = 8 * 60
MAX_RESUMES = 3
# Reuse a run's accounts and refuse to sign anyone up (a rerun against the same FLEET_ROOT/run).
NO_SIGNUPS = os.environ.get("FLEET_NO_SIGNUPS") == "1"
# Separates one run's accounts from another's: a sign-up address can only be used once.
TAG = os.environ.get("FLEET_TAG", "")
if not TAG:
    tagfile = ROOT / "run" / "tag"
    if not tagfile.exists():
        tagfile.parent.mkdir(parents=True, exist_ok=True)
        tagfile.write_text("mn" + secrets.token_hex(3))
    TAG = tagfile.read_text().strip()


def now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def load() -> dict:
    RUN.mkdir(parents=True, exist_ok=True)
    return json.loads(STATE.read_text()) if STATE.exists() else {"accounts": {}, "nodes": {}, "workspaces": {}}


def save(s: dict) -> None:
    tmp = STATE.with_suffix(".tmp")
    tmp.touch(mode=0o600)
    tmp.write_text(json.dumps(s, indent=1))
    tmp.replace(STATE)


class Api:
    def __init__(self, state: dict | None = None):
        self.s = state if state is not None else load()
        self.c = httpx.Client(base_url=API, timeout=90)
        self.events: list[dict] = []

    def _acct(self, key: str) -> dict:
        return self.s["accounts"][key]

    def token(self, key: str) -> str:
        a = self._acct(key)
        if time.time() - a["at"] > TOKEN_REUSE_S:
            r = self.c.post("/auth/refresh", json={"refresh_token": a["refresh"]})
            if r.status_code != 200:
                r = self.limited("POST", "/auth/login", json={"email": a["email"], "password": a["password"]})
            r.raise_for_status()
            b = r.json()
            a.update(token=b["token"], refresh=b.get("refresh_token", a["refresh"]), at=time.time())
            save(self.s)
        return a["token"]

    def limited(self, method: str, path: str, **kw) -> httpx.Response:
        """One call, waiting out a 429 as the server asks; never faster."""
        while True:
            r = self.c.request(method, path, **kw)
            if r.status_code != 429:
                return r
            wait = int(r.headers.get("Retry-After", "60"))
            print(f"{now()} 429 on {path}: waiting {wait}s", flush=True)
            self.events.append({"t": now(), "event": "429", "path": path})
            time.sleep(wait)

    def call(self, method: str, path: str, who: str | None = None, token: str | None = None, **kw) -> httpx.Response:
        h = kw.pop("headers", {})
        t = token or (self.token(who) if who else None)
        if t:
            h["Authorization"] = f"Bearer {t}"
        return self.limited(method, path, headers=h, **kw)

    def ok(self, method: str, path: str, who: str | None = None, **kw) -> dict | list:
        r = self.call(method, path, who, **kw)
        if r.status_code >= 300:
            raise SystemExit(f"{method} {path} -> {r.status_code} {r.text[:200]} cf-ray={r.headers.get('cf-ray')}")
        return r.json()

    def register(self, key: str, email: str, allow_new: bool = False) -> None:
        """`allow_new`: a sign-up even under FLEET_NO_SIGNUPS=1 (D remove-member's per-run address)."""
        if key in self.s["accounts"]:
            return
        if NO_SIGNUPS and not allow_new:
            raise SystemExit(f"FLEET_NO_SIGNUPS=1: {key} would be a new staging account")
        pw = secrets.token_urlsafe(18) + "aA1!"
        b = self.ok("POST", "/auth/register", json={"email": email, "password": pw})
        self.s["accounts"][key] = {"email": email, "password": pw, "token": b["token"], "refresh": b["refresh_token"], "at": time.time()}
        save(self.s)

    def provision(self, ws: str, owner_email: str, company: str) -> dict:
        key = f"owner-{ws}"
        t0 = time.time()
        self.register(key, owner_email)
        # Growth: workspace A has 12 nodes and their 12 people, plus test E's extra one each
        # stage; Starter allows 5 people and 3 computers (control's plan-limits.ts).
        sub = self.ok("POST", "/billing/subscribe", key, json={"plan": "growth"})
        tok = sub.get("token") or self.token(key)
        while True:
            r = self.call("POST", "/billing/confirm", token=tok, json={"subscription_id": sub["subscription_id"], "company_name": company})
            if r.status_code == 200:
                break
            if r.status_code != 503 or time.time() - t0 > 90:
                raise SystemExit(f"confirm -> {r.status_code} {r.text[:200]}")
            time.sleep(3)
        b = r.json()
        a = self._acct(key)
        a.update(token=b["token"], at=time.time())
        if b.get("refresh_token"):
            a["refresh"] = b["refresh_token"]
        me = self.ok("GET", "/auth/me", key)
        self.s["workspaces"][ws] = {"company": company, "org_id": me.get("orchestrator_id"), "provision_s": round(time.time() - t0, 1), "at": now()}
        save(self.s)
        return self.s["workspaces"][ws]

    def add_node(self, ws: str, n: int, name: str, clearance: str = "C", member: str | None = None) -> dict:
        """A member with their own node; identity written to run/<name>.env.

        `member`: an account of an earlier run that is still in the workspace (a removed node's
        owner), registered again with a new computer instead of signing someone up."""
        key = member or f"member-{ws}-{n}"
        email = self._acct(key)["email"] if member else f"delivered+{TAG}-{ws}-{n}@resend.dev"
        self.register(key, email)
        if member is None:
            self.ok("POST", "/relay/workspace-users/add", f"owner-{ws}", json={"email": email, "role": "user", "clearance": clearance})
        # Membership changes the account's workspace: a fresh token carries it.
        a = self._acct(key)
        a["at"] = 0
        device = Ed25519PrivateKey.generate()
        pub = device.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
        t0 = time.time()
        reg = self.ok("POST", "/aligner/register", key, json={"node_name": name, "device_public_key": _b64(pub)})
        if reg.get("device_key") is not True:
            raise SystemExit(f"{name}: registration without a device key")
        env = RUN / f"{name}.env"
        env.touch(mode=0o600)
        env.write_text(json.dumps({
            "SWARM_NODE_ID": reg["node_id"], "SWARM_ORG_ID": reg["orchestrator_id"], "SWARM_GRANT_ISSUER": reg["grant_issuer"],
            "SWARM_DEVICE_KEY": _b64(device.private_bytes_raw()), "SWARM_NODE_NAME": name, "SWARM_SERVER_URL": API,
        }))
        port = BASE_PORT + len(self.s["nodes"])
        self.s["nodes"][name] = {"ws": ws, "member": key, "node_id": reg["node_id"], "port": port, "register_s": round(time.time() - t0, 2), "at": now()}
        save(self.s)
        return self.s["nodes"][name]


def _b64(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def node_home(name: str) -> Path:
    return NODES / name


def corpus_dir(name: str) -> Path:
    return node_home(name) / "corpus"


def rust_home(name: str) -> Path:
    """The Rust node's HOME (`nodes/<name>/rust`; earlier runs kept the Python aligner's beside it)."""
    return node_home(name) / "rust"


def _pin(node: dict) -> list[str]:
    # One machine for a whole fleet: each node on a CPU of its own (FLEET_CPUS=0,1,2,...).
    cpus = [c for c in os.environ.get("FLEET_CPUS", "").split(",") if c]
    return ["taskset", "-c", cpus[(node["port"] - BASE_PORT) % len(cpus)]] if cpus else []


def start_node(name: str, state: dict) -> int:
    """One node process: its own HOME (so its own ~/.swarm), port and corpus."""
    return _start_rust(name, state)


def _storage_key(home: Path) -> str:
    """The node's at-rest key, made once, where the Rust node keeps it headless (TIDANI_HEADLESS=1):
    `aligner status` or `index` run by hand with this HOME find the same key."""
    d = home / ".swarm/agent/secrets"
    f = d / "aligner_storage_key"
    if not f.exists():
        d.mkdir(parents=True, exist_ok=True)
        d.chmod(0o700)
        fd = os.open(f, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w") as out:
            out.write(_b64(secrets.token_bytes(32)))
    return f.read_text().strip()


def _start_rust(name: str, state: dict) -> int:
    """The Rust node as the agent starts it (agent/src/process.rs, spawn_aligner): ids in the
    environment, the storage and device keys in one line on stdin, never in the environment."""
    node = state["nodes"][name]
    home = rust_home(name)
    al = home / ".swarm/aligner"
    al.mkdir(parents=True, exist_ok=True)
    sources = al / "sources.json"
    if not sources.exists():
        # The corpus at the path the classifications name (prepare_node), as one watched folder.
        sources.write_text(json.dumps({"sources": [{"id": str(uuid.uuid4()), "path": str(corpus_dir(name).absolute()), "kind": "directory"}]}))
    ident = json.loads((RUN / f"{name}.env").read_text())
    device = ident.pop("SWARM_DEVICE_KEY")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("SWARM_", "TIDANI_"))}
    env.update({"HOME": str(home), "USERPROFILE": str(home), "TIDANI_HEADLESS": "1", **ident})
    cmd = [*_pin(node), str(RUST_BIN), "serve", "--secrets-stdin", "--host", "127.0.0.1", "--port", str(node["port"])]
    if RUST_MODEL:
        cmd += ["--model-dir", RUST_MODEL]
    log = (ROOT / "logs" / f"{name}.log").open("ab")
    p = subprocess.Popen(cmd, cwd=str(home), env=env, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    # One short line: the pipe's buffer holds it, so this never waits on the node.
    p.stdin.write(f"{HANDOFF} storage={_storage_key(home)} device={device}\n".encode())
    p.stdin.close()
    (RUN / f"{name}.pid").write_text(str(p.pid))
    return p.pid


def health(name: str, state: dict) -> dict | None:
    """The node's local /health (the Rust node's needs no token), or None if it doesn't answer."""
    try:
        return httpx.get(f"http://127.0.0.1:{state['nodes'][name]['port']}/health", timeout=5).json()
    except (httpx.HTTPError, ValueError):
        return None


def _process(name: str) -> psutil.Process | None:
    f = RUN / f"{name}.pid"
    if not f.exists():
        return None
    try:
        p = psutil.Process(int(f.read_text()))
    except psutil.NoSuchProcess:
        return None
    return p if p.is_running() and p.status() != psutil.STATUS_ZOMBIE else None


def stop_node(name: str, force: bool = False) -> None:
    p = _process(name)
    if p is not None:
        p.kill() if force else p.terminate()


def stop_and_wait(name: str, limit: float = 40) -> None:
    stop_node(name)
    t0 = time.time()
    while alive(name) and time.time() - t0 < limit:
        time.sleep(1)
    if alive(name):
        stop_node(name, force=True)


def alive(name: str) -> bool:
    return _process(name) is not None


@dataclass
class Answer:
    prompt: str
    text: str = ""
    ttft: float | None = None
    total: float = 0.0
    done: dict | None = None
    error: dict | None = None
    close: int | None = None
    sid: str | None = None
    at: str = ""
    resumes: int = 0
    hung: bool = False
    steps: list[str] = field(default_factory=list)

    def record(self) -> dict:
        d = self.done or {}
        return {"at": self.at, "prompt": self.prompt[:300], "ttft": self.ttft, "total": round(self.total, 2), "sid": self.sid,
                "error": self.error, "close": self.close, "resumes": self.resumes, "hung": self.hung, "text": self.text,
                "nodes_queried": d.get("nodes_queried"), "conversation_id": d.get("conversation_id"),
                "sources": [{"node": x.get("node_id"), "source": x.get("source"), "snippet": (x.get("text") or "")[:300]} for x in d.get("sources", [])]}


async def ask(token: str, prompt: str, *, limit: float = 330, on_started=None, **opts) -> Answer:
    a = Answer(prompt=prompt, at=now())
    t0 = time.monotonic()
    ended = None
    try:
        seq = 0
        # As the app does: a socket cut mid-answer (1006) comes back and resumes after the last frame.
        for attempt in range(MAX_RESUMES + 1):
            try:
                async with websockets.connect(f"{WS}/relay/ws", subprotocols=[token], open_timeout=30, max_size=2**24) as ws:
                    await ws.send(json.dumps({"type": "resume", "sid": a.sid, "after": seq} if attempt else {"prompt": prompt, **opts}))
                    async with asyncio.timeout(limit):
                        async for raw in ws:
                            f = json.loads(raw)
                            t = f.get("type")
                            if t in ("token", "thinking_step"):
                                if f.get("seq", seq + 1) <= seq:
                                    continue
                                seq = f.get("seq", seq)
                            if t == "started":
                                a.sid = f.get("sid")
                                if on_started:
                                    on_started(a)
                            elif t == "token":
                                if a.ttft is None:
                                    a.ttft = round(time.monotonic() - t0, 2)
                                a.text += f.get("content", "")
                            elif t == "thinking_step":
                                a.steps.append(f.get("content", ""))
                            elif t == "done":
                                a.done = f
                                a.text = f.get("answer") or a.text
                                ended = time.monotonic()
                                break
                            elif t == "error":
                                a.error = {"code": f.get("code"), "message": f.get("message")}
                                ended = time.monotonic()
                                break
                a.close = None
                break
            except websockets.ConnectionClosed as e:
                a.close = e.code
                if e.code != 1006 or a.sid is None or a.resumes >= MAX_RESUMES:
                    break
                a.resumes += 1
    except TimeoutError:
        a.hung = True
    except websockets.InvalidStatus as e:
        a.close = e.response.status_code
    # Not after the `async with`: leaving it waits on the close handshake, up to close_timeout.
    a.total = (ended or time.monotonic()) - t0
    return a


def prepare_node(a: Api, name: str, key: list[dict]) -> None:
    """Register a node and classify its secret file, before anything is indexed. Nothing to do once registered."""
    if name in a.s["nodes"]:
        return
    ws = "b" if name.startswith("bravo") else "a"
    k = sum(1 for v in a.s["nodes"].values() if v["ws"] == ws) + 1
    a.add_node(ws, k, name)
    time.sleep(7)  # sign-up allows 10 a minute per address
    # Classified before indexing, so nothing is ever searchable at the wrong level.
    for e in key:
        if e["node"] == name and e["kind"] == "secret":
            path = corpus_dir(name) / "invented" / e["doc"]
            version = a.ok("GET", f"/relay/nodes/{name}/classifications", f"owner-{ws}")["version"]
            r = a.call(
                "POST", f"/relay/nodes/{name}/classifications", f"owner-{ws}",
                json={"path": str(path), "level": "ZZ", "expected_version": version},
            )
            if r.status_code != 200:
                raise SystemExit(f"classify {name}: {r.status_code} {r.text[:150]}")


def nodes_status(api: Api, ws: str) -> list[dict]:
    return api.ok("GET", "/relay/nodes", f"owner-{ws}")


def online(api: Api, ws: str, state: dict) -> list[str]:
    """The workspace's online nodes, wherever they run, in the order they were registered."""
    up = {x["name"] for x in nodes_status(api, ws) if x["status"] == "online"}
    return [n for n, v in state["nodes"].items() if v["ws"] == ws and n in up]


def routing(api: Api, ws: str) -> dict:
    return api.ok("GET", "/relay/routing", f"owner-{ws}")


def memory() -> dict:
    """Host memory: what can't be reclaimed, as a share of RAM; swap in use, in MB."""
    v, s = psutil.virtual_memory(), psutil.swap_memory()
    return {"used_pct": round((v.total - v.available) / v.total * 100, 1), "free_mb": v.available // 2**20, "swap_mb": s.used // 2**20}


def over_limit(start: dict, limit: float = float(os.environ.get("FLEET_MAX_USED_PCT", "95"))) -> bool:
    """Stop growing past ``limit`` percent of RAM, or as soon as the machine swaps."""
    m = memory()
    return m["used_pct"] > limit or m["swap_mb"] > start["swap_mb"] + int(os.environ.get("FLEET_SWAP_SLACK_MB", "0"))  # not psutil's sout: on macOS that counts ordinary page-outs


def rss_mb(name: str) -> int | None:
    p = _process(name)
    return None if p is None else p.memory_info().rss // 2**20
