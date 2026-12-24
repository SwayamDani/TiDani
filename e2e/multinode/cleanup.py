"""cleanup.py: stop every node and list what stays on staging; --delete removes FLEET_ROOT too.

Accounts and workspaces are left on staging and need an admin. They are written to
created.json next to this run's results, so keep that file: --delete moves it out first.
"""
import json
import shutil
import sys

from fleet import REPO, ROOT, TAG, Api, alive, now, stop_and_wait


def main() -> None:
    a = Api()
    for n in a.s["nodes"]:
        if alive(n):
            stop_and_wait(n)
    keep = REPO / "e2e/multinode/reports" / TAG
    created = {"at": now(), "accounts": [v["email"] for v in a.s["accounts"].values()], "workspaces": a.s["workspaces"],
               "nodes": {k: {"ws": v["ws"], "node_id": v["node_id"]} for k, v in a.s["nodes"].items()}}
    keep.mkdir(parents=True, exist_ok=True)
    (keep / "created.json").write_text(json.dumps(created, indent=1))
    print(json.dumps(created, indent=1))
    for folder in ("results", "logs"):
        if (ROOT / folder).exists():
            shutil.copytree(ROOT / folder, keep / folder, dirs_exist_ok=True)
    print(f"kept: {keep}")
    if "--delete" in sys.argv:
        shutil.rmtree(ROOT)
        print(f"deleted {ROOT}, including the accounts' passwords and the device keys")


if __name__ == "__main__":
    main()
