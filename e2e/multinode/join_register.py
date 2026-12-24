"""join_register.py N: register the member accounts delivered+<TAG>-a-1..N@resend.dev, with no
workspace made. Their owner then adds them in the app (Users → Add user); an account that
already exists joins at once, where a new address would get a pending invite instead."""
import sys
import time

from fleet import TAG, Api, now

a = Api()
for n in range(1, int(sys.argv[1]) + 1):
    key = f"member-a-{n}"
    if key in a.s["accounts"]:
        continue
    a.register(key, f"delivered+{TAG}-a-{n}@resend.dev")
    print(now(), key, "registered", flush=True)
    time.sleep(7)  # sign-up allows 10 a minute per address
