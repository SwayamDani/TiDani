"""One-time setup for a machine: a venv with the fleet scripts' dependencies, and LoTTE.

Run with any Python: ``python setup_fleet.py``. Needs uv on PATH. Everything lands in FLEET_ROOT
(default ~/swarm-fleet); nothing is written to the repo.
"""
import argparse
import os
import subprocess
import tarfile
import urllib.request
from pathlib import Path

ROOT = Path(os.environ.get("FLEET_ROOT", Path.home() / "swarm-fleet"))
LOTTE = "https://downloads.cs.stanford.edu/nlp/data/colbert/colbertv2/lotte.tar.gz"
VENV = ROOT / "venv"
PY = VENV / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
TOPICS = ("lifestyle", "recreation", "science", "technology", "writing")


# What the fleet scripts import. The nodes are Rust binaries (FLEET_RUST_BIN) and need none of it.
PACKAGES = ("cryptography", "httpx", "psutil", "pytest", "websockets")


def venv() -> None:
    env = {**os.environ, "UV_PYTHON_INSTALL_DIR": str(ROOT / "python")}
    if not PY.exists():
        subprocess.run(["uv", "venv", "--python", "3.12", str(VENV)], env=env, check=True)
    subprocess.run(["uv", "pip", "install", "--python", str(PY), *PACKAGES], env=env, check=True)


def lotte() -> None:
    """The 3.3 GB archive, unpacked to 5.7 GB and then removed. Only build_corpus.py needs it."""
    out = ROOT / "data/lotte"
    if (out / "lotte/writing/test/collection.tsv").exists():
        return
    out.mkdir(parents=True, exist_ok=True)
    archive = out / "lotte.tar.gz"
    if not archive.exists():
        print("downloading LoTTE (3.3 GB)...", flush=True)
        urllib.request.urlretrieve(LOTTE, archive)
    with tarfile.open(archive) as tar:
        tar.extractall(out, members=[m for m in tar if m.name.split("/")[1:2] and m.name.split("/")[1] in TOPICS], filter="data")
    archive.unlink()


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--no-lotte", action="store_true", help="skip the dataset download")
    p.add_argument("--lotte-only", action="store_true", help=argparse.SUPPRESS)
    args = p.parse_args()
    ROOT.mkdir(parents=True, exist_ok=True)
    if args.lotte_only:
        lotte()
        return
    venv()
    if not args.no_lotte:  # in the venv: an older system Python has no safe tar extraction
        subprocess.run([str(PY), __file__, "--lotte-only"], check=True)
    print(f"ready. Run the rest with: {PY}", flush=True)


if __name__ == "__main__":
    main()
