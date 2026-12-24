"""Bring the whole stack up, seed the workspaces, and hand the tests a way to ask questions.

Stages (the order matters — the aligners need the identities registration returns):

1. The stubs (the stub LLM in stub mode only) and the Workers (gateway, control
   and query under ``wrangler dev``). There is no other service: every request
   goes through the gateway, as in production.
2. Seed through the API, the way real users get there: accounts
   (``/auth/register``), paid workspaces (``/billing/subscribe`` and ``confirm``,
   Provision making each one's objects), members with chosen clearances
   (``/relay/workspace-users/add``), per-file classifications, and one node named
   ``laptop`` in each workspace (``/aligner/register``, with a device key).
3. Start the aligners with the identity registration returned, one at a time,
   each online before the next.
4. Wait until each workspace's node has finished indexing.

Two modes (``E2E_LLM``):

- ``stub`` (the default): a deterministic stub LLM that echoes what it is
  given, so tests can assert exactly which text reached the model.
- ``real``: QueryDO talks to real models through ``testing-server/`` on the
  host (``docker-compose.real-llm.yml``). Tests that rely on the stub are
  marked ``stub_llm`` and skipped; tests marked ``real_llm`` run only here.

A third workspace, ``c``, exists only for the API input tests
(``test_api_inputs.py``), so random input never disturbs the other tests' data.

Set ``E2E_KEEP=1`` to leave the stack running afterwards (for poking at it);
the next run tears it down first either way. Container logs are written to
``e2e/.runtime/logs/`` at the end of every run.
"""

from __future__ import annotations

import asyncio
import base64
import json
import os
import re
import subprocess
import time
from collections.abc import Iterator
from dataclasses import dataclass, field
from pathlib import Path

import httpx
import pytest
import websockets
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

E2E_DIR = Path(__file__).resolve().parents[1]
RUNTIME = E2E_DIR / ".runtime"
LLM_MODE = os.environ.get("E2E_LLM", "stub")
if LLM_MODE not in ("stub", "real"):
    raise RuntimeError("E2E_LLM must be 'stub' or 'real'")
REAL_LLM = LLM_MODE == "real"
# The testing server, as the host sees it (QueryDO reaches it via host.docker.internal).
TESTING_SERVER = os.environ.get("E2E_TESTING_SERVER", "http://127.0.0.1:8080")
# Real mode's models per stage (E2E_<STAGE>_MODEL overrides). Sized for an 8 GB GPU at the
# testing server's 8,192-token window: the 9B (5.6 GB) and the 0.8B (1.1 GB) stay loaded together;
# the 2B with the 9B (8.1 GB) would not, and every stage change would reload a model.
REAL_MODELS = {"REWRITE": "qwen3.5:0.8b", "SQL": "qwen3.5:9b", "DEEP": "qwen3.5:9b", "SYNTHESIS": "qwen3.5:9b"}
# What stands in for outside services. Real mode talks to the testing server instead of the
# stub LLM; the telemetry stub stays, so no run ever reports to a real Sentry or PostHog.
STUBS = ("stub-telemetry",) if REAL_LLM else ("stub-llm", "stub-telemetry")
COMPOSE = ["docker", "compose", "-f", str(E2E_DIR / "docker-compose.yml")] + (
    ["-f", str(E2E_DIR / "docker-compose.real-llm.yml")] if REAL_LLM else [])
ALIGNERS = ("aligner-a", "aligner-b")
GATEWAY = "http://127.0.0.1:28787"
GATEWAY_WS = "ws://127.0.0.1:28787"
STUB_LLM = "http://127.0.0.1:29000"
STUB_TELEMETRY = "http://127.0.0.1:29100"
PASSWORD = "e2e-Password-1234"
QUESTION = "What does the company handbook say about quarterly planning?"
# Access tokens live 10 minutes; one older than this is replaced before it is used.
TOKEN_REUSE_S = 8 * 60
# A question's socket frames that are the protocol's, not the answer's (UserDO).
PROTOCOL_FRAMES = ("hello", "started", "reauthed")

USERS = {
    "owner-a": ("owner-a@e2e.example", "ZZ"),
    "high-a": ("high-a@e2e.example", "ZZ"),
    "low-a": ("low-a@e2e.example", "A"),
    "owner-b": ("owner-b@e2e.example", "ZZ"),
    # Workspace c: only for the API input tests.
    "owner-c": ("owner-c@e2e.example", "ZZ"),
    "member-c": ("member-c@e2e.example", "B"),
}


@dataclass
class Answer:
    text: str
    frames: list[dict] = field(default_factory=list)
    first_token_s: float | None = None  # from sending the prompt
    total_s: float = 0.0

    @property
    def done(self) -> dict | None:
        return next((f for f in self.frames if f.get("type") == "done"), None)


@dataclass
class Stack:
    orgs: dict[str, str]
    nodes: dict[str, str]
    _tokens: dict[str, tuple[str, float]] = field(default_factory=dict)

    def token(self, user: str) -> str:
        """A fresh access token for ``user`` (signed in again once the last is old)."""
        cached = self._tokens.get(user)
        if cached is None or time.monotonic() - cached[1] > TOKEN_REUSE_S:
            cached = (_post("/auth/login", email=USERS[user][0], password=PASSWORD)["token"], time.monotonic())
            self._tokens[user] = cached
        return cached[0]

    def ask(self, user: str, prompt: str = QUESTION, timeout: float = 120.0, *, deep: bool = False) -> Answer:
        return asyncio.run(_ask(self.token(user), prompt, timeout, deep))

    def put(self, user: str, path: str, body: dict) -> httpx.Response:
        return httpx.put(f"{GATEWAY}{path}", json=body, headers={"Authorization": f"Bearer {self.token(user)}"}, timeout=30)

    def llm_requests(self) -> list[dict]:
        return httpx.get(f"{STUB_LLM}/_requests", timeout=10).json()

    def clear_llm_requests(self) -> None:
        httpx.delete(f"{STUB_LLM}/_requests", timeout=10)

    def compose(self, *args: str) -> str:
        return _compose(*args)

    def telemetry(self) -> list[dict]:
        """Everything Sentry and PostHog were sent (the stub's record)."""
        return httpx.get(f"{STUB_TELEMETRY}/_captured", timeout=10).json()

    def logs(self, *services: str) -> str:
        return _compose("logs", "--no-color", *services)

    def query_vars(self, **values: str) -> None:
        """Set the query Worker's tunable vars (``workers-tune``) and wait until it has reloaded with them."""
        if not values:
            return
        pairs = [part for name, value in values.items() for part in (name, value)]
        _compose("exec", "-T", "workers", "workers-tune", *pairs)

        def reloaded() -> bool:
            logs = self.logs("workers")
            return all(_last_printed(logs, name) == value for name, value in values.items())
        _wait_for(reloaded, f"the query Worker to reload with {values}", 120, 1)
        time.sleep(3)  # its bindings are printed before it serves

    def state_files_containing(self, needles: tuple[str, ...]) -> dict[str, list[str]]:
        """Which of the Workers' stored files (D1, every Durable Object, R2) hold each needle, in plaintext."""
        out: dict[str, list[str]] = {}
        for needle in needles:
            found = _compose("exec", "-T", "workers", "grep", "-r", "-l", "-a", "-F", "--", needle, "/state", check=False)
            if found.strip():
                out[needle] = found.split()
        return out


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _compose(*args: str, check: bool = True) -> str:
    result = subprocess.run([*COMPOSE, *args], check=False, capture_output=True, text=True, encoding="utf-8", errors="replace", cwd=E2E_DIR)
    if check and result.returncode != 0:
        raise RuntimeError(f"docker compose {' '.join(args)} failed:\n{result.stderr[-4000:]}")
    return result.stdout


def _last_printed(logs: str, name: str) -> str | None:
    """The value the query Worker last printed for its var ``name`` (wrangler's bindings table)."""
    found = re.findall(rf'\[query\] env\.{re.escape(name)} \("([^"]*)"\)', _ANSI.sub("", logs))
    return found[-1] if found else None


_ANSI = re.compile(r"\x1b\[[0-9;]*m")


async def _ask(token: str, prompt: str, timeout: float, deep: bool = False) -> Answer:
    """Ask a question the way the web UI does: over /relay/ws, token as the subprotocol."""
    frames: list[dict] = []
    async with websockets.connect(f"{GATEWAY_WS}/relay/ws", subprotocols=[token], open_timeout=30) as ws:
        await ws.send(json.dumps({"prompt": prompt, "deep_mode": deep}))
        sent = time.monotonic()
        deadline = sent + timeout
        first_token: float | None = None
        while time.monotonic() < deadline:
            raw = await asyncio.wait_for(ws.recv(), timeout=deadline - time.monotonic())
            frame = json.loads(raw)
            if frame.get("type") in PROTOCOL_FRAMES:
                continue
            frames.append(frame)
            if first_token is None and frame.get("type") == "token":
                first_token = time.monotonic() - sent
            if frame.get("type") in ("done", "error"):
                break
        total = time.monotonic() - sent
    text = "".join(f.get("content", "") for f in frames if f.get("type") == "token")
    return Answer(text=text, frames=frames, first_token_s=first_token, total_s=total)


def _wait_for(predicate, what: str, timeout: float, interval: float = 2.0):  # type: ignore[no-untyped-def]
    deadline = time.monotonic() + timeout
    last_error: Exception | None = None
    while time.monotonic() < deadline:
        try:
            result = predicate()
            if result:
                return result
        except Exception as exc:  # noqa: BLE001 — the stack is still starting; keep polling and report the last error
            last_error = exc
        time.sleep(interval)
    raise TimeoutError(f"timed out waiting for {what}" + (f" (last error: {last_error!r})" if last_error else ""))


def _patient_post(url: str, body: dict, headers: dict[str, str]) -> httpx.Response:
    """A POST that waits out a 429, as a client does: sign-in and registration allow 10 a
    minute per address, and every caller here shares one (the fuzzing spends them fast)."""
    deadline = time.monotonic() + 180
    while True:
        resp = httpx.post(url, json=body, headers=headers, timeout=30)
        if resp.status_code != 429 or time.monotonic() > deadline:
            return resp
        time.sleep(int(resp.headers.get("Retry-After", "10")))


def _post(path: str, token: str | None = None, /, **body: object) -> dict:
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    resp = _patient_post(f"{GATEWAY}{path}", body, headers)
    assert resp.status_code < 300, f"POST {path} -> {resp.status_code}: {resp.text}"
    return resp.json() if resp.content else {}


def _get(path: str, token: str) -> dict:
    resp = httpx.get(f"{GATEWAY}{path}", headers={"Authorization": f"Bearer {token}"}, timeout=30)
    assert resp.status_code < 300, f"GET {path} -> {resp.status_code}: {resp.text}"
    return resp.json()


def register(email: str) -> str:
    """A new account with no workspace, through the gateway; its access token."""
    resp = _patient_post(f"{GATEWAY}/auth/register", {"email": email, "password": PASSWORD}, {})
    assert resp.status_code < 300, f"register -> {resp.status_code}: {resp.text}"
    return resp.json()["token"]


def _write_env(name: str, values: dict[str, str]) -> None:
    RUNTIME.mkdir(exist_ok=True)
    (RUNTIME / name).write_text("".join(f"{k}={v}\n" for k, v in values.items()), encoding="utf-8")


def _save_logs() -> None:
    logs = RUNTIME / "logs"
    logs.mkdir(parents=True, exist_ok=True)
    for service in ("workers", *ALIGNERS, *STUBS):
        out = subprocess.run([*COMPOSE, "logs", "--no-color", service], check=False, capture_output=True, text=True, encoding="utf-8", errors="replace", cwd=E2E_DIR)
        (logs / f"{service}.log").write_text(out.stdout + out.stderr, encoding="utf-8")


def _b64url(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


# ---------------------------------------------------------------------------
# Seeding
# ---------------------------------------------------------------------------


# Each workspace with a node, and its owner.
_NODE_OWNERS = (("a", "owner-a"), ("b", "owner-b"))
# A large set takes a while to embed on the aligner's CPU.
INDEX_TIMEOUT_S = float(os.environ.get("E2E_INDEX_TIMEOUT_S", "900"))


def workspace(owner_token: str, company: str) -> str:
    """A paid workspace for the account ``owner_token`` names, as Provision makes it; its id."""
    # Growth (25 people, 15 computers): test_routing.py's crowd puts 14 more people and nodes in
    # org b beside its laptop, past Starter's 5 and 3 (control's plan-limits.ts).
    sub = _post("/billing/subscribe", owner_token, plan="growth")

    def confirmed() -> dict | None:
        resp = httpx.post(f"{GATEWAY}/billing/confirm", json={"subscription_id": sub["subscription_id"], "company_name": company},
                          headers={"Authorization": f"Bearer {sub['token']}"}, timeout=60)
        if resp.status_code == 503:  # Provision outlasted the wait: confirm again, as the answer says
            return None
        assert resp.status_code == 200, f"confirm -> {resp.status_code}: {resp.text}"
        return resp.json()

    done = _wait_for(confirmed, f"workspace {company!r} to be provisioned", 120, 2)
    return str(_get("/auth/me", done["token"])["orchestrator_id"])


def add_member(admin_token: str, email: str, role: str, clearance: str) -> None:
    """``email``'s account into the admin's workspace. A person with an account is in at once; the invite mail goes nowhere."""
    _post("/relay/workspace-users/add", admin_token, email=email, role=role, clearance=clearance)


def register_node(token: str, name: str) -> tuple[dict, Ed25519PrivateKey]:
    """The caller's node, with a new device key: what registration answered, and the key."""
    device = Ed25519PrivateKey.generate()
    reg = _post("/aligner/register", token, node_name=name,
                device_public_key=_b64url(device.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)))
    assert reg.get("device_key") is True, reg
    return reg, device


# What tests/test_routing.py asks about: org b's node alone holds it, in enough chunks for a profile.
ROUTING_QUESTIONS = (
    "How should a beekeeper treat varroa mites in late summer?",
    "When should honey supers be added to a hive during the nectar flow?",
    "What is the right way to feed a weak bee colony before winter?",
)


def _write_routing_corpus() -> None:
    target = RUNTIME / "corpus-routing"
    target.mkdir(parents=True, exist_ok=True)
    tasks = ("inspect the brood frames", "treat for varroa mites", "add honey supers", "feed sugar syrup", "requeen the colony", "check for swarm cells")
    seasons = ("early spring", "late spring", "the nectar flow", "late summer", "autumn", "the winter cluster")
    sections = []
    for i in range(120):
        task, season = tasks[i % len(tasks)], seasons[(i // len(tasks)) % len(seasons)]
        sections.append(
            f"## Apiary procedure {i + 1}\n\nDuring {season} the beekeeper should {task} in every hive of the apiary. "
            f"Open each hive calmly with the smoker lit, lift the frames one by one, and look for the queen, for capped brood "
            f"and for signs of mites or foulbrood. Record the colony's strength and its stores of honey and pollen in the "
            f"apiary log, and close the hive before the bees grow restless. A weak colony may need feeding or combining.\n"
        )
    (target / "beekeeping-manual.md").write_text("# The apiary manual\n\n" + "\n".join(sections), encoding="utf-8")


def _seed() -> Stack:
    tokens: dict[str, str] = {}
    for key, (email, _) in USERS.items():
        tokens[key] = _post("/auth/register", email=email, password=PASSWORD)["token"]

    orgs: dict[str, str] = {}
    workspaces = [("owner-a", "a", "E2E Org A"), ("owner-b", "b", "E2E Org B"), ("owner-c", "c", "E2E Org C")]
    for owner, org, company in workspaces:
        orgs[org] = workspace(tokens[owner], company)

    # Members and clearances, added by their workspace's owner (Provision seats the owner as an
    # admin at ZZ, so they can see everything in their org).
    for key, (email, level) in USERS.items():
        if key.startswith("owner"):
            continue
        add_member(tokens[f"owner-{key.rsplit('-', 1)[1]}"], email, "user", level)

    nodes: dict[str, str] = {}
    for org, owner in _NODE_OWNERS:
        reg, device = register_node(tokens[owner], "laptop")
        nodes[org] = reg["node_id"]
        # What the desktop app passes a registered node: its pinned identity and its device key.
        _write_env(f"aligner-{org}.env", {
            "SWARM_NODE_ID": reg["node_id"],
            "SWARM_ORG_ID": reg["orchestrator_id"],
            "SWARM_GRANT_ISSUER": reg["grant_issuer"],
            "SWARM_DEVICE_KEY": _b64url(device.private_bytes_raw()),
        })

    # Per-file levels, authored like an admin would, before the nodes index. The app sends the
    # absolute path the node reports for each source, so that's what's used.
    # Each edit names the rules' version it was made against, as the API requires.
    version = _get("/relay/nodes/laptop/classifications", tokens["owner-a"])["version"]
    for path, level in (("/corpus/internal.md", "M"), ("/corpus/secret.md", "ZZ"), ("/corpus/sales.csv", "M")):
        version = _post(
            "/relay/nodes/laptop/classifications", tokens["owner-a"], path=path, level=level, expected_version=version,
        )["version"]
    version = _get("/relay/nodes/laptop/classifications", tokens["owner-b"])["version"]
    _post("/relay/nodes/laptop/classifications", tokens["owner-b"], path="/corpus/secret.md", level="ZZ", expected_version=version)

    now = time.monotonic()
    return Stack(orgs=orgs, nodes=nodes, _tokens={k: (t, now) for k, t in tokens.items()})


def _nodes_online(s: Stack) -> None:
    """Each aligner up, one at a time, and its node online before the next starts."""
    for (org, owner), aligner in zip(_NODE_OWNERS, ALIGNERS, strict=True):
        _compose("up", "-d", aligner)
        _wait_for(
            lambda owner=owner: any(
                n.get("name") == "laptop" and n.get("status") == "online"
                for n in httpx.get(
                    f"{GATEWAY}/relay/nodes", headers={"Authorization": f"Bearer {s.token(owner)}"}, timeout=10,
                ).json()
            ),
            f"org {org}'s node to come online",
            600,
        )


# ---------------------------------------------------------------------------
# The fixture
# ---------------------------------------------------------------------------


def _cites(answer: Answer, name: str) -> bool:
    done = answer.done
    return bool(done) and any(str(src.get("source", "")).endswith(name) for src in done.get("sources", []))


def _real_llm_preflight() -> None:
    """Real mode needs the testing server on the host, with the models the stack is told to use."""
    key = os.environ.get("E2E_LLM_API_KEY", "")
    headers = {"Authorization": f"Bearer {key}"} if key else {}
    try:
        models = httpx.get(f"{TESTING_SERVER}/v1/models", headers=headers, timeout=10).json()["data"]
    except Exception as exc:  # noqa: BLE001 — any failure here means the testing server is not ready
        pytest.exit(f"E2E_LLM=real: the testing server at {TESTING_SERVER} is not answering ({exc!r}). "
                    "Start it: cd testing-server && uv run run.py", returncode=2)
    have = {m["id"] for m in models}
    for stage, model in REAL_MODELS.items():  # compose inherits these
        os.environ.setdefault(f"E2E_{stage}_MODEL", model)
    wanted = {os.environ[f"E2E_{stage}_MODEL"] for stage in REAL_MODELS}
    if not wanted <= have:
        pytest.exit(f"E2E_LLM=real: the testing server lacks {sorted(wanted - have)} (has {sorted(have)})", returncode=2)
    # Load each model once before the clock starts on any session.
    for model in sorted(wanted):
        httpx.post(f"{TESTING_SERVER}/v1/chat/completions", headers=headers, timeout=600, json={
            "model": model, "messages": [{"role": "user", "content": "Reply with OK."}], "max_tokens": 5})


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    """``stub_llm`` tests need the echoing stub; ``real_llm`` tests need real models."""
    for item in items:
        if REAL_LLM and item.get_closest_marker("stub_llm"):
            item.add_marker(pytest.mark.skip(reason="relies on the stub LLM (E2E_LLM=stub)"))
        if not REAL_LLM and item.get_closest_marker("real_llm"):
            item.add_marker(pytest.mark.skip(reason="needs real models (E2E_LLM=real)"))


@pytest.fixture(scope="session")
def stack() -> Iterator[Stack]:
    _compose("down", "-v", "--remove-orphans", check=False)
    if RUNTIME.exists():
        for f in RUNTIME.glob("*.env"):
            f.unlink()
    if REAL_LLM:
        _real_llm_preflight()
    _write_routing_corpus()
    _compose("build")
    _compose("up", "-d", *STUBS)
    try:
        if not REAL_LLM:
            _wait_for(lambda: httpx.get(f"{STUB_LLM}/healthz", timeout=5).status_code == 200, "the stub LLM", 60)
        _compose("up", "-d", "--wait", "workers")
        s = _seed()
        _nodes_online(s)

        # A node has indexed once an answer to this question cites this document: true with either LLM.
        for org, owner in _NODE_OWNERS:
            _wait_for(lambda owner=owner: _cites(s.ask(owner, QUESTION, timeout=300), "public.md"),
                      f"org {org}'s node to index", INDEX_TIMEOUT_S, 5)

        yield s
    finally:
        _save_logs()
        if os.environ.get("E2E_KEEP") != "1":
            _compose("down", "-v", "--remove-orphans", check=False)
