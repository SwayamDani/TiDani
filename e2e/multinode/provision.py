"""provision.py [name...]: the two workspaces, as sign-up and billing make them, then the named
nodes registered and classified. Safe to run once per FLEET_TAG. With several machines, name
every node here, on one machine, before copying run/ to the others."""
import json
import sys

from fleet import ROOT, TAG, Api, now, prepare_node, save


def main() -> None:
    a = Api()
    for ws, mail, company in (("a", f"staging-owner-{TAG}@example.com", f"Multinode A {TAG}"), ("b", f"staging-owner-{TAG}-b@example.com", f"Multinode B {TAG}")):
        if ws in a.s["workspaces"]:
            continue
        w = a.provision(ws, mail, company)
        print(now(), ws, company, f"{w['provision_s']} s", flush=True)
    if "team" not in a.s:
        a.ok("POST", "/relay/teams", "owner-a", json={"name": f"fleet-{TAG}"})
        a.s["team"] = f"fleet-{TAG}"
        save(a.s)
    if sys.argv[1:]:
        key = json.loads((ROOT / "data/answer-key.json").read_text())
        for n in sys.argv[1:]:
            prepare_node(a, n, key)
            print(now(), n, "registered", flush=True)


if __name__ == "__main__":
    main()
