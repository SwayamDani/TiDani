"""The rest of the OpenAI-compatible surface QueryDO expects.

llama-server (llama.py) serves chat. The rest is here:

- ``GET  /v1/models``                — each chat model, with ``max_model_len`` (the context
  llama.py gives it, ``CHAT_MODELS``);
- ``POST /tokenize``                 — exact token counts with the model's own Hugging
  Face tokenizer (``Qwen/Qwen3.5-*`` for ``qwen3.5:*``; override with ``HF_TOKENIZERS``);
- ``POST /v1/rerank``                — ``RERANKER_MODEL`` through its llama-server; any other
  cross-encoder a request names loaded here, Cohere/Jina format;
- ``POST /v1/audio/transcriptions``  — Whisper through faster-whisper (CTranslate2, int8 on the
  CPU; ``WHISPER_MODEL``), any audio format (PyAV, no ffmpeg install needed), long
  recordings in full, silence and noise skipped by its voice-activity filter.

Every model is loaded on first use and kept.
"""
from __future__ import annotations

import asyncio
import io
import logging
import math
import os
import re
import threading
from typing import Any

import httpx
from fastapi import APIRouter, File, Form, HTTPException, UploadFile
from pydantic import BaseModel

import llama

logger = logging.getLogger("swarm.server")
router = APIRouter()

# Every request names its model, as with any OpenAI-compatible server; these are only
# the defaults for a request that names none.
# A cross-encoder: a Hugging Face id or a local folder.
RERANKER_MODEL = os.getenv("RERANKER_MODEL", "BAAI/bge-reranker-v2-m3")
# What the reranker can read of a question and a document together. llama-server refuses more;
# a cross-encoder would truncate. A few are kept for its special tokens.
_RERANK_TOKENS = 508
_RERANK_QUESTION_TOKENS = 128
# A faster-whisper size (tiny, base, small, medium, large-v3, large-v3-turbo, ...), a Hugging
# Face repo of a CTranslate2 Whisper model, or a local folder holding one.
WHISPER_MODEL = os.getenv("WHISPER_MODEL", "small")
# The NVIDIA GPU is the chat models': what loads here runs on the CPU unless told otherwise.
TORCH_DEVICE = os.getenv("TORCH_DEVICE", "cpu")
WHISPER_DEVICE = os.getenv("WHISPER_DEVICE", "cpu")
WHISPER_COMPUTE_TYPE = os.getenv("WHISPER_COMPUTE_TYPE", "int8")
_locks_lock = threading.Lock()
_locks: dict[str, threading.Lock] = {}
_loaded: dict[str, Any] = {}


def _hf_repo(model: str) -> str:
    """The Hugging Face repository holding ``model``'s tokenizer.

    Ollama names models its own way (``qwen3.5:9b``); their tokenizers live on Hugging Face
    (``Qwen/Qwen3.5-9B``). A Hugging Face id or a local folder is used as given.
    """
    if "/" in model or "\\" in model:
        return model
    overrides = dict(
        pair.split("=", 1) for pair in os.getenv("HF_TOKENIZERS", "").split(",") if "=" in pair
    )
    if model in overrides:
        return overrides[model]
    match = re.fullmatch(r"qwen3\.5:([\d.]+)b", model.strip().lower())
    if match:
        return f"Qwen/Qwen3.5-{match.group(1).upper()}B"
    raise HTTPException(status_code=400, detail=f"no tokenizer known for {model!r}; set HF_TOKENIZERS")


def _cached(key: str, load):
    """Load a model once and keep it. One lock per model: downloading one (minutes, the first
    time) never holds up a request for another that is already loaded."""
    if key in _loaded:
        return _loaded[key]
    with _locks_lock:
        lock = _locks.setdefault(key, threading.Lock())
    with lock:
        if key not in _loaded:
            logger.info("loading %s (first use)", key)
            _loaded[key] = load()
        return _loaded[key]


def _model(kind: str, name: str, load):
    """The ``kind`` model the request named; a name this server cannot load is a 404,
    as a chat model not served here is."""
    try:
        return _cached(f"{kind}:{name}", load)
    except Exception as exc:
        logger.warning("cannot load %s model %r: %s", kind, name, type(exc).__name__)
        raise HTTPException(status_code=404, detail=f"The {kind} model {name!r} is not available here") from exc


# ── /v1/models ───────────────────────────────────────────────────────────


@router.get("/v1/models")
async def models() -> dict[str, Any]:
    return {"object": "list", "data": [
        {"id": name, "object": "model", "owned_by": "testing-server", "max_model_len": chat.context}
        for name, chat in llama.CHATS.items()
    ]}


# ── /tokenize ────────────────────────────────────────────────────────────


class TokenizeRequest(BaseModel):
    model: str
    prompt: str
    add_special_tokens: bool = False


def _tokenizer(repo: str):
    def load():
        from huggingface_hub import hf_hub_download
        from tokenizers import Tokenizer

        return Tokenizer.from_file(hf_hub_download(repo, "tokenizer.json"))

    return _model("tokenizer", repo, load)


@router.post("/tokenize")
def tokenize(req: TokenizeRequest) -> dict[str, Any]:
    ids = _tokenizer(_hf_repo(req.model)).encode(req.prompt, add_special_tokens=req.add_special_tokens).ids
    chat = llama.CHATS.get(req.model)
    return {"count": len(ids), "max_model_len": chat.context if chat else None, "tokens": ids}


# ── /v1/rerank ───────────────────────────────────────────────────────────


class RerankRequest(BaseModel):
    model: str | None = None
    query: str
    documents: list[str]
    top_n: int | None = None


@router.post("/v1/rerank")
def rerank(req: RerankRequest) -> dict[str, Any]:
    if not req.documents:
        return {"results": []}

    name = req.model or RERANKER_MODEL

    def load():
        from sentence_transformers import CrossEncoder

        return CrossEncoder(name, device=TORCH_DEVICE)

    if name == RERANKER_MODEL:
        scores = _rerank_on_llama(name, req.query, req.documents)
    else:
        scores = _model("rerank", name, load).predict([(req.query, d) for d in req.documents], batch_size=32)
    results = sorted(({"index": i, "relevance_score": float(s)} for i, s in enumerate(scores)),
                     key=lambda r: r["relevance_score"], reverse=True)
    return {"model": name, "results": results[: req.top_n] if req.top_n else results}


def _cut(tokenizer, text: str, tokens: int) -> str:
    """``text``, up to the end of its ``tokens``-th token."""
    offsets = tokenizer.encode(text, add_special_tokens=False).offsets
    return text[: offsets[tokens - 1][1]] if len(offsets) > tokens else text


def _rerank_on_llama(name: str, query: str, documents: list[str]) -> list[float]:
    tokenizer = _tokenizer(name)
    query = _cut(tokenizer, query, _RERANK_QUESTION_TOKENS)
    room = _RERANK_TOKENS - len(tokenizer.encode(query, add_special_tokens=False).ids)
    try:
        r = httpx.post(f"{llama.RERANK_URL}/v1/rerank", timeout=120, json={
            "query": query, "documents": [_cut(tokenizer, d, room) for d in documents]})
        r.raise_for_status()
    except httpx.HTTPError as exc:
        raise HTTPException(status_code=502, detail="the reranker is unreachable") from exc
    scores = [0.0] * len(documents)
    for result in r.json()["results"]:
        # Raw logits: a cross-encoder gives 0 to 1, and QueryDO cuts on the ratio to the best.
        scores[result["index"]] = 1 / (1 + math.exp(-result["relevance_score"]))
    return scores


# ── /v1/audio/transcriptions ─────────────────────────────────────────────


def _decode(audio: bytes, sampling_rate: int = 16_000):
    """Any container (webm, ogg, wav, mp3, m4a) → mono float32 at ``sampling_rate``, via PyAV.

    Ours, not faster_whisper.decode_audio: that passes PyAV a ``metadata_errors``
    argument the PyAV this server uses (19) no longer accepts.
    """
    import av
    import numpy as np

    with av.open(io.BytesIO(audio)) as container:
        resampler = av.AudioResampler(format="flt", layout="mono", rate=sampling_rate)
        samples = []
        for frame in container.decode(audio=0):
            for out in resampler.resample(frame):
                samples.append(out.to_ndarray().reshape(-1))
        for out in resampler.resample(None):
            samples.append(out.to_ndarray().reshape(-1))
    return np.concatenate(samples) if samples else np.zeros(0, dtype="float32")


@router.post("/v1/audio/transcriptions")
async def transcriptions(file: UploadFile = File(...), model: str = Form(default="")) -> dict[str, str]:
    audio = await file.read()
    try:
        samples = await asyncio.to_thread(_decode, audio)
    except Exception as exc:
        raise HTTPException(status_code=415, detail="unreadable audio") from exc
    if samples.size == 0:
        return {"text": ""}
    # Whisper runs on the CPU: in a worker thread, so a recording being transcribed never
    # holds up an answer that is streaming.
    return {"text": await asyncio.to_thread(_transcribe, samples, model or WHISPER_MODEL)}


def _transcribe(samples, name: str) -> str:
    def load():
        from faster_whisper import WhisperModel

        return WhisperModel(name, device=WHISPER_DEVICE, compute_type=WHISPER_COMPUTE_TYPE)

    whisper = _model("transcription", name, load)
    # The voice-activity filter drops silence and noise before Whisper sees them: Whisper
    # otherwise invents words for them ("Thank you very much"). Long audio is read in full.
    segments, _info = whisper.transcribe(samples, beam_size=5, vad_filter=True)
    return " ".join(segment.text.strip() for segment in segments).strip()
