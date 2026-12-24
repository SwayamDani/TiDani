"""E11 — every HTTP operation, under generated input, never fails with a server error.

Schemathesis reads the API's snapshot (``cloud/api/openapi.json``) and, for every
operation, through the gateway as a client reaches it, sends boundary and invalid
values for every parameter and body field (its ``coverage`` phase) and then
randomised ones (``fuzzing``), as three callers: nobody, and a member and an admin
of workspace ``c`` (seeded only for this). The superadmin plane is the admin
Worker's, behind Cloudflare Access, and not in the snapshot. The one check is the
one that matters to a client: whatever it sends, the answer is a deliberate
2xx/3xx/4xx, never a 5xx.

Excluded, for signed-in callers only: sign-out and account deletion, which would
end the caller's session mid-run (both are tested explicitly below). Everything
else is in, the OAuth callbacks included: without a sign-in in progress they
never reach the provider, and must answer 400.
Reports land in ``e2e/.runtime/schemathesis/``.
"""

from __future__ import annotations

import os
import subprocess
import uuid

import httpx
import pytest

from tests.conftest import E2E_DIR, GATEWAY, RUNTIME, Stack, register

pytestmark = pytest.mark.e2e

SCHEMA = E2E_DIR.parent / "cloud" / "api" / "openapi.json"
EXAMPLES = os.environ.get("E2E_FUZZ_EXAMPLES", "25")
SEED = os.environ.get("E2E_FUZZ_SEED", "20261012")
ENDS_SESSION = r"^/auth/(sign-out|account)$"


def _fuzz(name: str, token: str | None) -> None:
    report = RUNTIME / "schemathesis" / name
    report.mkdir(parents=True, exist_ok=True)
    command = [
        "st", "run", str(SCHEMA), "--url", GATEWAY,
        "--checks", "not_a_server_error",
        "--phases", "examples,coverage,fuzzing",
        "--max-examples", EXAMPLES, "--seed", SEED, "--workers", "4",
        "--request-timeout", "60", "--continue-on-failure",
        # A generator giving up on a path parameter isn't a finding: the check is the API's answers.
        "--suppress-health-check=filter_too_much",
        "--report", "junit", "--report-dir", str(report),
    ]
    if token:
        command += ["--header", f"Authorization: Bearer {token}", "--exclude-path-regex", ENDS_SESSION]
    env = {**os.environ, "PYTHONIOENCODING": "utf-8", "PYTHONUTF8": "1", "NO_COLOR": "1"}
    result = subprocess.run(command, cwd=E2E_DIR, env=env, check=False, capture_output=True, text=True,
                            encoding="utf-8", errors="replace", timeout=3600)
    (report / "output.txt").write_text(result.stdout + result.stderr, encoding="utf-8")
    assert result.returncode == 0, (
        f"server errors under generated input as {name}; see {report / 'output.txt'}\n" + result.stdout[-6000:])


@pytest.mark.parametrize("role", ["anonymous", "member-c", "owner-c"])
def test_e11_no_operation_fails_with_a_server_error(stack: Stack, role: str) -> None:
    token = None if role == "anonymous" else stack.token(role)
    _fuzz(role, token)


def _account() -> tuple[str, str]:
    email = f"fuzz-{uuid.uuid4().hex[:8]}@e2e.example"
    token = register(email)
    return email, token


def test_e11_signing_out_ends_every_token(stack: Stack) -> None:
    _, token = _account()
    headers = {"Authorization": f"Bearer {token}"}
    assert httpx.get(f"{GATEWAY}/auth/me", headers=headers, timeout=30).status_code == 200
    assert httpx.post(f"{GATEWAY}/auth/sign-out", headers=headers, timeout=30).status_code < 300
    assert httpx.get(f"{GATEWAY}/auth/me", headers=headers, timeout=30).status_code == 401
    assert httpx.post(f"{GATEWAY}/auth/sign-out", headers=headers, timeout=30).status_code == 401


def test_e11_deleting_an_account_is_clean(stack: Stack) -> None:
    _, token = _account()
    headers = {"Authorization": f"Bearer {token}"}
    assert httpx.delete(f"{GATEWAY}/auth/account", headers=headers, timeout=30).status_code < 300
    assert httpx.get(f"{GATEWAY}/auth/me", headers=headers, timeout=30).status_code == 401
    assert httpx.delete(f"{GATEWAY}/auth/account", headers=headers, timeout=30).status_code == 401


@pytest.mark.parametrize("header", ["", "Bearer", "Bearer null", "Bearer a.b.c", "Basic dXNlcjpwYXNz", "bearer x" * 500])
def test_e11_a_bad_authorization_header_is_a_401_everywhere(stack: Stack, header: str) -> None:
    for path in ("/auth/me", "/relay/nodes", "/relay/history/conversations", "/relay/teams", "/billing/status"):
        status = httpx.get(f"{GATEWAY}{path}", headers={"Authorization": header} if header else {}, timeout=30).status_code
        assert status in (401, 403), (path, header[:20], status)
