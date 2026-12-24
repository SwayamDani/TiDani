"""Staging credentials: read ../../cloudflare.env (git-ignored, one `label = value` per line) and
check them, write the files Terraform reads, and set up the shell. Prints names and results,
never a value.

    uv run --with boto3 python cloud/infra/credentials.py check      # do they work?
    uv run --with boto3 python cloud/infra/credentials.py profiles   # ~/.aws profiles, never overwritten
    uv run --with boto3 python cloud/infra/credentials.py files      # terraform.tfvars and backend.hcl, never overwritten
    eval "$(uv run --with boto3 python cloud/infra/credentials.py env)"   # CLOUDFLARE_API_TOKEN, AWS_PROFILE

Two AWS profiles, because the R2 state bucket and the AWS account both speak AWS's credential
chain and would otherwise fight over AWS_ACCESS_KEY_ID: `swarm-r2` is the backend's (named in
backend.hcl), `swarm-staging` the AWS provider's (AWS_PROFILE).
"""
from __future__ import annotations

import json
import shlex
import sys
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
ENV_FILE = REPO / "cloudflare.env"
STAGING = Path(__file__).resolve().parent / "envs" / "staging"
CREDENTIALS = Path.home() / ".aws" / "credentials"
LABELS = (
    "account_id", "staging-api-url", "r2-access-key-id", "r2-secret-access-key",
    "Terraform-API-token", "aws-access-key", "aws-secret-access-key",
)
ZONE = "example.com"
STATE_BUCKET = "swarm-staging-tfstate"
REGIONS = ("us-east-1", "eu-west-1")


def load() -> dict[str, str]:
    values: dict[str, str] = {}
    for line in ENV_FILE.read_text().splitlines():
        if "=" in line and not line.lstrip().startswith("#"):
            label, value = (part.strip() for part in line.split("=", 1))
            values[label] = value.strip("\"'")
    missing = [label for label in LABELS if not values.get(label)]
    if missing:
        sys.exit(f"cloudflare.env lacks: {', '.join(missing)}")
    return values


def cloudflare(token: str, path: str) -> tuple[int, dict]:
    request = urllib.request.Request(f"https://api.cloudflare.com/client/v4{path}", headers={"Authorization": f"Bearer {token}"})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, json.load(response)
    except urllib.error.HTTPError as err:
        try:
            return err.code, json.load(err)
        except ValueError:
            return err.code, {}


def report(ok: bool, what: str, detail: str = "") -> bool:
    print(f"  {'PASS' if ok else 'FAIL'}  {what}{' — ' + detail if detail and not ok else ''}")
    return ok


def errors(body: dict) -> str:
    return "; ".join(e.get("message", "") for e in body.get("errors") or [])[:200]


def check() -> int:
    import boto3
    from botocore.config import Config
    from botocore.exceptions import BotoCoreError, ClientError

    v = load()
    token, account = v["Terraform-API-token"], v["account_id"]
    results: list[bool] = []
    print("Cloudflare")
    status, body = cloudflare(token, f"/accounts/{account}/tokens/verify")
    if status != 200:  # a user-owned token verifies at /user/tokens/verify
        status, body = cloudflare(token, "/user/tokens/verify")
    results.append(report(status == 200 and body.get("result", {}).get("status") == "active", "the Terraform token is active", errors(body)))
    status, body = cloudflare(token, f"/zones?name={ZONE}&account.id={account}")
    results.append(report(status == 200 and len(body.get("result", [])) == 1, f"it reaches the zone {ZONE} in this account", errors(body)))
    for what, path in (("D1", "d1/database"), ("R2", "r2/buckets"), ("Queues", "queues"), ("Workers", "workers/scripts"), ("Tunnels", "cfd_tunnel?is_deleted=false")):
        status, body = cloudflare(token, f"/accounts/{account}/{path}")
        results.append(report(status == 200, f"it can read {what}", errors(body)))
    status, body = cloudflare(token, f"/accounts/{account}/r2/buckets")
    if status == 200:
        names = [b["name"] for b in body.get("result", {}).get("buckets", [])]
        results.append(report(STATE_BUCKET in names, f"the state bucket {STATE_BUCKET} exists", f"buckets: {', '.join(names) or 'none'}"))

    print("R2 state bucket (the S3 keys)")
    try:
        s3 = boto3.client(
            "s3", endpoint_url=f"https://{account}.r2.cloudflarestorage.com", region_name="auto",
            aws_access_key_id=v["r2-access-key-id"], aws_secret_access_key=v["r2-secret-access-key"],
            config=Config(s3={"addressing_style": "path"}, retries={"max_attempts": 1}),
        )
        s3.list_objects_v2(Bucket=STATE_BUCKET, MaxKeys=1)
        s3.put_object(Bucket=STATE_BUCKET, Key="credentials-check", Body=b"")
        s3.delete_object(Bucket=STATE_BUCKET, Key="credentials-check")
        results.append(report(True, "the keys read and write the state bucket"))
    except (BotoCoreError, ClientError) as err:
        results.append(report(False, "the keys read and write the state bucket", type(err).__name__ + ": " + str(err)[:160]))

    print("AWS")
    try:
        session = boto3.Session(aws_access_key_id=v["aws-access-key"], aws_secret_access_key=v["aws-secret-access-key"])
        identity = session.client("sts", region_name=REGIONS[0]).get_caller_identity()
        results.append(report(True, "the keys are accepted", ""))
        print(f"        account …{identity['Account'][-4:]}, {identity['Arn'].split(':', 5)[-1].split('/')[0]}")
        for region in REGIONS:
            session.client("kms", region_name=region).list_keys(Limit=1)
            results.append(report(True, f"it can use KMS in {region}"))
        session.client("iam").list_users(MaxItems=1)
        results.append(report(True, "it can use IAM"))
    except (BotoCoreError, ClientError) as err:
        results.append(report(False, "AWS", type(err).__name__ + ": " + str(err)[:160]))

    print(f"\n{sum(results)} passed, {len(results) - sum(results)} failed")
    return 0 if all(results) else 1


def profiles() -> None:
    v = load()
    CREDENTIALS.parent.mkdir(mode=0o700, exist_ok=True)
    present = CREDENTIALS.read_text() if CREDENTIALS.exists() else ""
    wanted = {
        "swarm-r2": (v["r2-access-key-id"], v["r2-secret-access-key"]),
        "swarm-staging": (v["aws-access-key"], v["aws-secret-access-key"]),
    }
    add = ""
    for name, (key, secret) in wanted.items():
        if f"[{name}]" in present:
            print(f"  kept   [{name}] (already in {CREDENTIALS})")
        else:
            add += f"\n[{name}]\naws_access_key_id = {key}\naws_secret_access_key = {secret}\n"
            print(f"  added  [{name}]")
    if add:
        with CREDENTIALS.open("a") as f:
            f.write(add)
        CREDENTIALS.chmod(0o600)


def files() -> None:
    v = load()
    tfvars, backend = STAGING / "terraform.tfvars", STAGING / "backend.hcl"
    if tfvars.exists():
        print(f"  kept   {tfvars.name}")
    else:
        tfvars.write_text(f'cloudflare_account_id = "{v["account_id"]}"\n')
        print(f"  wrote  {tfvars.name}")
    if backend.exists():
        print(f"  kept   {backend.name}")
    else:
        text = (STAGING / "backend.hcl.example").read_text().replace("<account id>", v["account_id"])
        backend.write_text(text.rstrip("\n") + '\nprofile                     = "swarm-r2"\n')
        print(f"  wrote  {backend.name}")


def env() -> None:
    v = load()
    print(f"export CLOUDFLARE_API_TOKEN={shlex.quote(v['Terraform-API-token'])}")
    print("export AWS_PROFILE=swarm-staging")


if __name__ == "__main__":
    command = sys.argv[1] if len(sys.argv) == 2 else ""
    if command == "check":
        sys.exit(check())
    elif command in ("profiles", "files", "env"):
        {"profiles": profiles, "files": files, "env": env}[command]()
    else:
        sys.exit(__doc__)
