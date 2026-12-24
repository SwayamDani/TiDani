"""join_start.py name...: start each indexed node and keep this process alive, restarting any that
die. Run it as a service: a node is started detached from its parent, but a service that exits
takes its whole process group with it. No owner token: nodes come online on their own."""
import sys
import time

from fleet import Api, alive, memory, now, start_node

a = Api()
names = sys.argv[1:]
for n in names:
    if not alive(n):
        start_node(n, a.s)
        print(now(), n, "started", memory(), flush=True)
        time.sleep(15)  # a node's memory peaks as it builds its profile: one at a time
while True:
    time.sleep(30)
    for n in names:
        if not alive(n):
            print(now(), n, "died: restarting", flush=True)
            start_node(n, a.s)
