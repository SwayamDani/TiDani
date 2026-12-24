"""join_nodes.py: register one node per member account made by join_register.py, for a workspace
whose owner added those members in the app. No owner token is needed: a member registers their own
node. Writes run/<name>.env and one state.<vm>.json per machine (no accounts in it), to copy over."""
import base64
import json
import sys
import time

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

from fleet import API, RUN, BASE_PORT, Api, _b64, now

# member n runs node PLAN[n-1]; the machines keep the corpora they already have.
PLAN = {
    "a": ["lifestyle-a", "recreation-a", "science-a", "technology-a"],
    "b": ["lifestyle-b", "recreation-b", "science-b", "technology-b"],
    "c": ["extra-a", "extra-b", "bravo-a", "bravo-b"],
}
a = Api()
n = 0
for vm, names in PLAN.items():
    state = {"accounts": {}, "workspaces": {}, "nodes": {}}
    for i, name in enumerate(names):
        n += 1
        key = f"member-a-{n}"
        env = RUN / f"{name}.env"
        if name not in a.s["nodes"]:
            a._acct(key)["at"] = 0  # a fresh token carries the workspace the owner added them to
            device = Ed25519PrivateKey.generate()
            pub = device.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
            reg = a.ok("POST", "/aligner/register", key, json={"node_name": name, "device_public_key": _b64(pub)})
            if reg.get("device_key") is not True:
                raise SystemExit(f"{name}: registration without a device key")
            env.touch(mode=0o600)
            env.write_text(json.dumps({
                "SWARM_NODE_ID": reg["node_id"], "SWARM_ORG_ID": reg["orchestrator_id"], "SWARM_GRANT_ISSUER": reg["grant_issuer"],
                "SWARM_DEVICE_KEY": _b64(device.private_bytes_raw()), "SWARM_NODE_NAME": name, "SWARM_SERVER_URL": API,
            }))
            a.s["nodes"][name] = {"ws": "a", "member": key, "vm": vm, "node_id": reg["node_id"], "port": BASE_PORT + i, "at": now()}
            from fleet import save
            save(a.s)
            print(now(), name, "registered as", key, "org", reg["orchestrator_id"][:8], flush=True)
            time.sleep(2)
        state["nodes"][name] = a.s["nodes"][name]
    (RUN / f"state.{vm}.json").write_text(json.dumps(state))
