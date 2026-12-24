"""The models' processes: one llama-server per chat model, one for the reranker.

Ollama decides for itself what fits, and on an 8 GB GPU it put a 0.8B 80% on the CPU next to
a 9B. Started directly, each model stays where it is told. Nothing new is installed: the
llama-server, its GPU backends and the chat models' files are the ones Ollama already has
(``ollama pull`` is still how a model arrives). Ollama itself is idle and holds no memory.

- ``CHAT_MODELS``: ``name=context`` pairs, on ``CHAT_DEVICE`` (the NVIDIA GPU). A 9B at
  32,768 and a 0.8B at 4,096 take 7.1 GB of 8 GB, entirely on the GPU. Keep contexts on the
  GPU: moving them to RAM saves 0.4 GB and makes generation 2-3 times slower.
- ``RERANK_GGUF``: on ``RERANK_DEVICE`` (the Intel GPU), twice the CPU's speed, and clear of
  the chat models. Device names: ``llama-server --list-devices``.

Started by run.py, which reuses a server already answering on its port.
"""
from __future__ import annotations

import json
import os
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

import httpx
from huggingface_hub import hf_hub_download

LLAMA_HOME = Path(os.getenv("LLAMA_HOME", "/usr/local/lib/ollama"))
OLLAMA_MODELS = Path(os.getenv("OLLAMA_MODELS", "/usr/share/ollama/.ollama/models"))
CHAT_DEVICE = os.getenv("CHAT_DEVICE", "CUDA0")
RERANK_DEVICE = os.getenv("RERANK_DEVICE", "Vulkan0")
# Hugging Face repo, then the file in it.
RERANK_GGUF = os.getenv("RERANK_GGUF", "gpustack/bge-reranker-v2-m3-GGUF/bge-reranker-v2-m3-Q8_0.gguf")
_PORT = int(os.getenv("LLAMA_PORT", "8091"))
_CHAT_MODELS = os.getenv("CHAT_MODELS", "qwen3.5:9b=32768,qwen3.5:0.8b=4096")
_STARTUP_SECONDS = 180


@dataclass(frozen=True)
class Chat:
    url: str
    port: int
    context: int


CHATS: dict[str, Chat] = {}
for _offset, _pair in enumerate(p for p in _CHAT_MODELS.split(",") if p.strip()):
    _name, _context = _pair.strip().rsplit("=", 1)
    CHATS[_name] = Chat(f"http://127.0.0.1:{_PORT + _offset}", _PORT + _offset, int(_context))
RERANK_PORT = _PORT + len(CHATS)
RERANK_URL = f"http://127.0.0.1:{RERANK_PORT}"


def _ollama_file(model: str) -> Path:
    """The GGUF Ollama stored for ``model``."""
    name, _, tag = model.partition(":")
    manifest = OLLAMA_MODELS / "manifests/registry.ollama.ai/library" / name / (tag or "latest")
    try:
        layers = json.loads(manifest.read_text())["layers"]
    except OSError as exc:
        raise RuntimeError(f"Ollama lacks {model}: ollama pull {model}") from exc
    digest = next(l["digest"] for l in layers if l["mediaType"].endswith(".model"))
    return OLLAMA_MODELS / "blobs" / digest.replace(":", "-")


def _backends() -> Path:
    """A folder of Ollama's backends, to start llama-server in: it finds them in its working
    directory, and Ollama keeps its GPU ones in subfolders."""
    folder = Path(tempfile.mkdtemp(prefix="llama-backends-"))
    for backend in [*LLAMA_HOME.glob("libggml-cpu-*.so"), LLAMA_HOME / "cuda_v13/libggml-cuda.so",
                    LLAMA_HOME / "vulkan/libggml-vulkan.so"]:
        (folder / backend.name).symlink_to(backend)
    return folder


def _alive(port: int) -> bool:
    try:
        return httpx.get(f"http://127.0.0.1:{port}/health", timeout=2).status_code == 200
    except httpx.HTTPError:
        return False


def start() -> list[subprocess.Popen]:
    """Every model loaded and answering, or an error saying why not. One at a time: each
    measures the GPU's free memory as it loads."""
    wanted = [(c.port, ["-m", str(_ollama_file(name)), "-a", name, "-c", str(c.context), "-dev", CHAT_DEVICE])
              for name, c in CHATS.items()]
    repo, _, file = RERANK_GGUF.rpartition("/")
    wanted.append((RERANK_PORT, ["-m", hf_hub_download(repo, file), "--reranking", "-c", "4096", "-b", "4096",
                                 "-ub", "1024", "-dev", RERANK_DEVICE]))
    backends = _backends()
    env = {**os.environ, "LD_LIBRARY_PATH": f"{LLAMA_HOME}:{LLAMA_HOME}/cuda_v13:{LLAMA_HOME}/vulkan"}
    processes: list[subprocess.Popen] = []
    for port, args in wanted:
        if _alive(port):
            continue
        log = backends / f"llama-{port}.log"
        with log.open("wb") as out:
            process = subprocess.Popen(
                [str(LLAMA_HOME / "llama-server"), "--host", "127.0.0.1", "--port", str(port), "-np", "1",
                 "-ngl", "all", "--jinja", *args],
                cwd=backends, env=env, stdout=out, stderr=subprocess.STDOUT)
        processes.append(process)
        deadline = time.monotonic() + _STARTUP_SECONDS
        while not _alive(port):
            if process.poll() is not None or time.monotonic() > deadline:
                stop(processes)
                raise RuntimeError(f"llama-server on port {port} did not start; see {log}")
            time.sleep(0.5)
    return processes


def stop(processes: list[subprocess.Popen]) -> None:
    for process in processes:
        process.terminate()
    for process in processes:
        process.wait(timeout=30)
