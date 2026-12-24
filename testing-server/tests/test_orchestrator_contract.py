"""The testing server answers every call the pipeline makes, as the orchestrator made it.

The orchestrator was deleted at RFC 0001 P6.4; QueryDO makes the same calls over fetch
(cloud/packages/context/src/llm.ts), and these tests keep the OpenAI SDK's view of them.

Real models only, no stubs: llama-server serves chat, the model's own Hugging Face
tokenizer counts, the cross-encoder ranks, faster-whisper transcribes recorded
speech (tests/fixtures/). Each test calls the way ``orchestrator/src/llm/client.py``
did, with the orchestrator's OpenAI SDK version (pinned in pyproject.toml).
Failures are real failures too: a model not served here, a llama-server on a closed port,
bytes that aren't audio.

Needs the models in ``CHAT_MODELS`` pulled in Ollama, and starts them (llama.py) unless they
are already up. The first run downloads the tokenizer, the reranker and the Whisper model.
"""
from __future__ import annotations

import io
import os
import wave
from collections.abc import Iterator
from dataclasses import replace
from pathlib import Path

import httpx
import llama
import main
import openai
import openai_contract
import pytest

BASE = "http://testing-server/v1"
CHAT_MODEL = os.getenv("TEST_CHAT_MODEL", "qwen3.5:0.8b")
RERANK_MODEL = "BAAI/bge-reranker-v2-m3"
WHISPER = "small"
FIXTURES = Path(__file__).parent / "fixtures"
MESSAGES = [{"role": "system", "content": "Answer in one short sentence."},
            {"role": "user", "content": "What colour is the sky on a clear day?"}]


@pytest.fixture(scope="session", autouse=True)
def _models_running() -> Iterator[None]:
    processes = llama.start()
    yield
    llama.stop(processes)


@pytest.fixture(autouse=True)
def _no_api_key(monkeypatch):
    monkeypatch.setattr(main, "_API_KEY", "")


def _transport() -> httpx.ASGITransport:
    return httpx.ASGITransport(app=main.app)


def _openai(api_key: str = "unused") -> openai.AsyncOpenAI:
    """The orchestrator's client (LLM._openai_for), pointed at the app in-process."""
    return openai.AsyncOpenAI(base_url=BASE, api_key=api_key, max_retries=0, timeout=600,
                              http_client=httpx.AsyncClient(transport=_transport(), timeout=600))


def _http(api_key: str | None = None) -> httpx.AsyncClient:
    """The orchestrator's plain client (LLM._http_for)."""
    headers = {"Authorization": f"Bearer {api_key}"} if api_key else {}
    return httpx.AsyncClient(transport=_transport(), headers=headers, timeout=600)


# ── /v1/chat/completions ─────────────────────────────────────────────────


class TestChat:
    async def test_complete(self):
        """LLM.complete: an answer, and its usage."""
        response = await _openai().chat.completions.create(model=CHAT_MODEL, messages=MESSAGES, max_tokens=64)
        assert response.choices[0].message.content.strip()
        assert response.usage.prompt_tokens > 0 and response.usage.completion_tokens > 0

    async def test_an_answer_cut_off_by_max_tokens_says_so(self):
        response = await _openai().chat.completions.create(model=CHAT_MODEL, messages=MESSAGES, max_tokens=1)
        assert response.choices[0].finish_reason == "length"

    async def test_stream(self):
        """LLM.stream: content deltas, OpenAI chunk fields, then the usage chunk it asks for."""
        stream = await _openai().chat.completions.create(
            model=CHAT_MODEL, messages=MESSAGES, max_tokens=64, stream=True, stream_options={"include_usage": True})
        text, usage, finish = "", None, None
        async for chunk in stream:
            assert chunk.object == "chat.completion.chunk" and chunk.model == CHAT_MODEL and chunk.created
            if chunk.usage is not None:
                usage = chunk.usage
            if chunk.choices:
                text += chunk.choices[0].delta.content or ""
                finish = chunk.choices[0].finish_reason or finish
        assert text.strip()
        assert finish in ("stop", "length")
        assert usage.prompt_tokens > 0 and usage.completion_tokens > 0

    async def test_a_model_not_served_here_fails_the_call_not_the_answer(self):
        """It used to stream nothing, successfully: the person got an empty answer."""
        with pytest.raises(openai.NotFoundError):
            await _openai().chat.completions.create(model="no-such-model:1b", messages=MESSAGES, stream=True)

    async def test_a_prompt_too_long_for_the_context_fails_the_call(self):
        huge = [{"role": "user", "content": "word " * (llama.CHATS[CHAT_MODEL].context * 2)}]
        with pytest.raises(openai.BadRequestError):
            await _openai().chat.completions.create(model=CHAT_MODEL, messages=huge, stream=True)

    async def test_the_answer_is_not_spent_thinking(self):
        response = await _openai().chat.completions.create(model=CHAT_MODEL, messages=MESSAGES, max_tokens=32)
        assert "blue" in response.choices[0].message.content.lower()

    async def test_a_server_down_is_a_502(self, monkeypatch):
        down = replace(llama.CHATS[CHAT_MODEL], url="http://127.0.0.1:9")  # nothing listens there
        monkeypatch.setitem(llama.CHATS, CHAT_MODEL, down)
        with pytest.raises(openai.InternalServerError):
            await _openai().chat.completions.create(model=CHAT_MODEL, messages=MESSAGES, stream=True)


# ── /v1/models and /tokenize ─────────────────────────────────────────────


async def test_models_report_their_context_length():
    """LLM.context_length reads max_model_len for the stage's model."""
    async with _http() as client:
        body = (await client.get(f"{BASE}/models")).json()
    lengths = {m["id"]: m["max_model_len"] for m in body["data"]}
    assert lengths == {name: chat.context for name, chat in llama.CHATS.items()}


async def test_tokenize_counts_with_the_models_own_tokenizer():
    """ServerTokens posts to /tokenize at the root (not under /v1) and reads count."""
    async with _http() as client:
        async def count(text: str) -> int:
            response = await client.post("http://testing-server/tokenize", json={
                "model": CHAT_MODEL, "prompt": text, "add_special_tokens": False})
            assert response.status_code == 200, response.text
            return response.json()["count"]

        short, long = await count("Hello world."), await count("Hello world. " * 50)
    assert 0 < short < long


async def test_tokenize_takes_a_hugging_face_id_as_given():
    async with _http() as client:
        response = await client.post("http://testing-server/tokenize", json={
            "model": "Qwen/Qwen3.5-0.8B", "prompt": "Hello world.", "add_special_tokens": False})
    assert response.status_code == 200 and response.json()["count"] > 0


async def test_a_tokenizer_it_cannot_load_is_a_404():
    async with _http() as client:
        response = await client.post("http://testing-server/tokenize", json={
            "model": "no-such-org/no-such-model", "prompt": "x", "add_special_tokens": False})
    assert response.status_code == 404


# ── /v1/rerank ───────────────────────────────────────────────────────────


async def test_rerank_puts_the_relevant_document_first():
    """LLM.rerank: Cohere/Jina format, a score per document by index."""
    documents = ["The cafeteria serves lunch from noon.",
                 "Q3 revenue grew 12% on the back of the new sales plan.",
                 "Parking permits are renewed every January."]
    async with _http() as client:
        response = await client.post(f"{BASE}/rerank", json={
            "model": RERANK_MODEL, "query": "How did revenue change in Q3?", "documents": documents})
    scores = {r["index"]: r["relevance_score"] for r in response.json()["results"]}
    assert set(scores) == {0, 1, 2}
    assert max(scores, key=scores.get) == 1


async def test_rerank_scores_are_between_0_and_1_and_a_long_document_is_cut_to_fit():
    """QueryDO cuts on the ratio to the best score, and chunks are not all short."""
    documents = ["word " * 3000, "Q3 revenue grew 12% on the back of the new sales plan."]
    async with _http() as client:
        response = await client.post(f"{BASE}/rerank", json={
            "model": RERANK_MODEL, "query": "How did revenue change in Q3?", "documents": documents})
    assert response.status_code == 200, response.text
    results = response.json()["results"]
    assert results[0]["index"] == 1
    assert all(0 <= r["relevance_score"] <= 1 for r in results)


async def test_rerank_uses_the_model_the_request_names():
    other = "cross-encoder/ms-marco-MiniLM-L-6-v2"
    async with _http() as client:
        response = await client.post(f"{BASE}/rerank", json={
            "model": other, "query": "How did revenue change in Q3?",
            "documents": ["Parking permits renew in January.", "Q3 revenue grew 12%."]})
    assert response.json()["model"] == other
    assert f"rerank:{other}" in openai_contract._loaded
    assert max(response.json()["results"], key=lambda r: r["relevance_score"])["index"] == 1


async def test_a_rerank_model_it_cannot_load_is_a_404():
    async with _http() as client:
        response = await client.post(f"{BASE}/rerank", json={
            "model": "no-such-org/no-such-reranker", "query": "q", "documents": ["d"]})
    assert response.status_code == 404


# ── /v1/audio/transcriptions ─────────────────────────────────────────────


def _speech(name: str) -> bytes:
    return (FIXTURES / name).read_bytes()


def _wav(frames: bytes) -> bytes:
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(16_000)
        w.writeframes(frames)
    return buffer.getvalue()


def _frames(name: str) -> bytes:
    with wave.open(str(FIXTURES / name), "rb") as w:
        return w.readframes(w.getnframes())


def _words(text: str) -> str:
    return "".join(c for c in text.lower() if c.isalnum() or c == " ")


class TestTranscription:
    async def test_a_spoken_question_is_transcribed(self):
        """LLM.transcribe: multipart model + file, the words back."""
        result = await _openai().audio.transcriptions.create(
            model=WHISPER, file=("question.wav", _speech("question.wav"), "audio/wav"))
        assert "sales plan" in _words(result.text) and "third quarter" in _words(result.text)

    async def test_a_recording_longer_than_30_seconds_is_read_in_full(self):
        """Speech, 35 s of silence, speech: both questions come back."""
        long = _wav(_frames("question.wav") + b"\x00\x00" * 16_000 * 35 + _frames("followup.wav"))
        result = await _openai().audio.transcriptions.create(model=WHISPER, file=("long.wav", long, "audio/wav"))
        assert "sales plan" in _words(result.text) and "company handbook" in _words(result.text)

    async def test_silence_is_not_turned_into_words(self):
        """Whisper invents text for audio without speech; the voice-activity filter stops it."""
        result = await _openai().audio.transcriptions.create(
            model=WHISPER, file=("quiet.wav", _wav(b"\x00\x00" * 16_000 * 5), "audio/wav"))
        assert result.text.strip() == ""

    async def test_the_model_the_request_names_is_the_one_used(self):
        result = await _openai().audio.transcriptions.create(
            model="tiny", file=("followup.wav", _speech("followup.wav"), "audio/wav"))
        assert "transcription:tiny" in openai_contract._loaded
        assert "handbook" in _words(result.text)

    async def test_a_transcription_model_it_cannot_load_is_a_404(self):
        with pytest.raises(openai.NotFoundError):
            await _openai().audio.transcriptions.create(
                model="no-such-whisper", file=("question.wav", _speech("question.wav"), "audio/wav"))

    async def test_audio_it_cannot_read_is_a_415(self):
        """The orchestrator turns 415 into invalid_request: the person is told to record again."""
        with pytest.raises(openai.APIStatusError) as raised:
            await _openai().audio.transcriptions.create(model=WHISPER, file=("x.webm", b"not audio", "audio/webm"))
        assert raised.value.status_code == 415


# ── the API key ──────────────────────────────────────────────────────────


class TestTheApiKey:
    @pytest.fixture(autouse=True)
    def _key(self, monkeypatch):
        monkeypatch.setattr(main, "_API_KEY", "s3cret")

    @pytest.mark.parametrize(("method", "path"), [
        ("GET", "/v1/models"), ("POST", "/v1/chat/completions"), ("POST", "/v1/rerank"),
        ("POST", "/v1/audio/transcriptions"), ("POST", "/tokenize"),
    ])
    async def test_every_orchestrator_route_needs_it(self, method, path):
        async with _http("wrong") as client:
            response = await client.request(method, f"http://testing-server{path}")
        assert response.status_code == 401

    async def test_the_right_key_is_let_through(self):
        async with _http("s3cret") as client:
            assert (await client.get(f"{BASE}/models")).status_code == 200

    async def test_health_needs_no_key(self):
        async with _http() as client:
            assert (await client.get("http://testing-server/health")).status_code == 200
