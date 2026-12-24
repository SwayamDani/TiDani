"""reuse_check.py name...: before a rerun on an earlier run's run/ (FLEET_NO_SIGNUPS=1), check
that it can be reused as it is: every account still logs in, each workspace still exists, and
every named node is still registered there. Reads only; signs no one up and registers nothing.
"""
import sys

from fleet import TAG, Api, nodes_status, now


def main() -> None:
    a = Api()
    names = sys.argv[1:]
    problems = []
    if a.s.get("workspaces", {}).keys() < {"a", "b"}:
        problems.append(f"workspaces in run/: {sorted(a.s.get('workspaces', {}))}")
    missing = [n for n in names if n not in a.s["nodes"]]
    if missing:
        problems.append(f"not in run/state.json: {missing}")
    for ws in ("a", "b"):
        try:
            listed = {x["name"]: x for x in nodes_status(a, ws)}
        except SystemExit as e:  # a refused login or call: the account is gone
            problems.append(f"workspace {ws}: {e}")
            continue
        mine = [n for n in names if a.s["nodes"].get(n, {}).get("ws") == ws]
        gone = [n for n in mine if n not in listed]
        if gone:
            problems.append(f"workspace {ws}: no longer registered: {gone}")
        print(now(), f"workspace {ws}: {len(mine) - len(gone)}/{len(mine)} nodes registered", flush=True)
    for key in [k for k in a.s["accounts"] if k.startswith("member-")]:
        node = next((n for n, v in a.s["nodes"].items() if v["member"] == key and n in names), None)
        if node is None:
            continue
        try:
            a.token(key)
        except Exception as e:  # noqa: BLE001 - any failure means this member can't be reused
            problems.append(f"{key} ({node}): {type(e).__name__}")
    if problems:
        raise SystemExit(f"run/ (tag {TAG}) can't be reused:\n  " + "\n  ".join(problems))
    print(now(), f"run/ (tag {TAG}) reusable: {len(names)} nodes, {len(a.s['accounts'])} accounts", flush=True)


if __name__ == "__main__":
    main()
