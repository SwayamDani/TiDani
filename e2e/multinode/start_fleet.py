"""start_fleet.py name...: start indexed nodes one by one until they are online and profiled.

Anything else still running is stopped first. Stops growing at the resource limit and reports
the highest count reached.
"""
import os
import sys
import time

from fleet import Api, alive, memory, nodes_status, now, over_limit, routing, start_node, stop_and_wait


def main() -> None:
    a = Api()
    names = sys.argv[1:]
    for n in a.s["nodes"]:
        if alive(n) and n not in names:
            stop_and_wait(n)
    start = memory()
    print("idle", start, flush=True)
    started = []
    for n in names:
        if alive(n):
            started.append(n)
            continue
        t0 = time.time()
        start_node(n, a.s)
        ws = a.s["nodes"][n]["ws"]
        while time.time() - t0 < 300:
            if any(x["name"] == n and x["status"] == "online" for x in nodes_status(a, ws)):
                break
            time.sleep(2)
        time.sleep(float(os.environ.get("FLEET_SETTLE_S", "10")))  # a node's memory peaks minutes in, building its profile
        print(now(), n, f"online {time.time() - t0:.0f} s", memory(), flush=True)
        started.append(n)
        if over_limit(start):
            print(f"LIMIT: stopping at {len(started)} nodes", flush=True)
            break
    want = sum(1 for n in started if a.s["nodes"][n]["ws"] == "a")
    t0 = time.time()
    r = routing(a, "a")
    while time.time() - t0 < 900 and r["profiled"] < want:
        time.sleep(10)
        r = routing(a, "a")
    print(now(), f"profiled after {time.time() - t0:.0f} s", r, memory(), flush=True)


if __name__ == "__main__":
    main()
