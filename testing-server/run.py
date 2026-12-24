import os
import shutil
import subprocess
import sys
from pathlib import Path

import uvicorn

PORT = int(os.getenv("PORT", "8080"))
TOKEN_FILE = Path.home() / ".config/swarm-tunnel/token"


def start_tunnel() -> subprocess.Popen | None:
    """cloudflared, connecting this server to the Cloudflare Tunnel that routes its hostname."""
    if os.getenv("TUNNEL", "on") == "off":  # everything on this machine: nothing to connect
        print("[tunnel] off", flush=True)
        return None
    token = os.getenv("TUNNEL_TOKEN", "")
    if not token and TOKEN_FILE.exists():
        token = TOKEN_FILE.read_text().strip()
    if not token:
        print("[tunnel] no TUNNEL_TOKEN \u2014 skipping tunnel", flush=True)
        return None
    binary = shutil.which("cloudflared") or shutil.which("cloudflared", path=str(Path.home() / ".local/bin"))
    if binary is None:
        print("[tunnel] cloudflared not installed \u2014 skipping tunnel", flush=True)
        return None
    print(f"[tunnel] cloudflared connecting this server on port {PORT}", flush=True)
    return subprocess.Popen([binary, "tunnel", "--no-autoupdate", "run"], env={**os.environ, "TUNNEL_TOKEN": token})


def check_api_key() -> None:
    key = os.getenv("API_KEY", "")
    if not key:
        print(
            "[warn] API_KEY is not set — the server will accept unauthenticated "
            "requests. Set API_KEY in your .env before exposing it through the tunnel.",
            flush=True,
        )


if __name__ == "__main__":
    # Load .env if present
    try:
        from dotenv import load_dotenv
        load_dotenv()
    except ImportError:
        pass

    check_api_key()

    # After load_dotenv: it reads its settings on import.
    import atexit

    import llama

    # ROLE=aux: the second server (see aux_proxy.py), CPU only: no llama-servers, nothing to warm.
    aux = os.getenv("ROLE") == "aux"
    if not aux:
        atexit.register(llama.stop, llama.start())

    # Every model loaded and tried once before the tunnel connects, so the first question never
    # meets a cold one; then kept warm while the server runs (warm.py).
    import warm

    if not aux:
        warm.warm_up()
        warm.keep_warm(PORT)
    # The keep-warm calls come from this machine: leave them out of uvicorn's access log.
    import logging

    class _NotLocal(logging.Filter):
        def filter(self, record: logging.LogRecord) -> bool:
            return not (isinstance(record.args, tuple) and record.args and str(record.args[0]).startswith("127.0.0.1"))

    logging.getLogger("uvicorn.access").addFilter(_NotLocal())
    tunnel = start_tunnel()
    if tunnel is not None:
        atexit.register(tunnel.terminate)

    uvicorn.run(
        "main:app",
        host="0.0.0.0",
        port=PORT,
    )
