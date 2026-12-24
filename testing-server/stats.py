import time
from collections import defaultdict
from dataclasses import dataclass, field

# Reference prices per 1M tokens (input, output) in USD.
# These are Groq list prices — useful as a "what would this cost on a cloud API" estimate.
_PRICE_PER_M: dict[str, tuple[float, float]] = {
    "llama3.1:8b":          (0.05,  0.08),
    "llama3.2:3b":          (0.04,  0.04),
    "llama3.3:70b":         (0.59,  0.79),
    "qwen3.5:0.6b":         (0.02,  0.02),
    "qwen3.5:0.8b":         (0.02,  0.02),
    "qwen3.5:2b":           (0.03,  0.03),
    "qwen3.5:9b":           (0.08,  0.10),
    "qwen3.5:14b":          (0.15,  0.20),
    "mistral:7b":           (0.05,  0.08),
    "gemma3:2b":            (0.03,  0.03),
    "gemma3:12b":           (0.10,  0.12),
    "whisper:base":         (0.00,  0.00),
}
_DEFAULT_PRICE = (0.05, 0.08)


@dataclass
class _ModelStats:
    requests: int = 0
    prompt_tokens: int = 0
    completion_tokens: int = 0

    @property
    def total_tokens(self) -> int:
        return self.prompt_tokens + self.completion_tokens

    @property
    def avg_prompt(self) -> float:
        return round(self.prompt_tokens / self.requests, 1) if self.requests else 0.0

    @property
    def avg_completion(self) -> float:
        return round(self.completion_tokens / self.requests, 1) if self.requests else 0.0

    @property
    def avg_total(self) -> float:
        return round(self.total_tokens / self.requests, 1) if self.requests else 0.0


class TokenCounter:
    def __init__(self) -> None:
        self._models: dict[str, _ModelStats] = defaultdict(_ModelStats)
        self._start = time.time()

    def record(self, model: str, prompt_tokens: int, completion_tokens: int) -> None:
        s = self._models[model]
        s.requests += 1
        s.prompt_tokens += prompt_tokens
        s.completion_tokens += completion_tokens

    def _estimate_cost(self, model: str, prompt_tokens: int, completion_tokens: int) -> float:
        # Strip tags like :latest so lookup still hits  e.g. "llama3.1:8b"
        key = model.replace(":latest", "")
        price_in, price_out = _PRICE_PER_M.get(key, _DEFAULT_PRICE)
        return round(
            (prompt_tokens / 1_000_000) * price_in +
            (completion_tokens / 1_000_000) * price_out,
            6,
        )

    def reset(self) -> None:
        self._models.clear()
        self._start = time.time()

    def summary(self) -> dict:
        uptime_s = int(time.time() - self._start)

        per_model = {}
        total_requests = 0
        total_prompt = 0
        total_completion = 0
        total_cost = 0.0

        for model, s in self._models.items():
            cost = self._estimate_cost(model, s.prompt_tokens, s.completion_tokens)
            per_model[model] = {
                "requests":          s.requests,
                "prompt_tokens":     s.prompt_tokens,
                "completion_tokens": s.completion_tokens,
                "total_tokens":      s.total_tokens,
                "avg_prompt_tokens":     s.avg_prompt,
                "avg_completion_tokens": s.avg_completion,
                "avg_total_tokens":      s.avg_total,
                "estimated_cost_usd":    cost,
            }
            total_requests  += s.requests
            total_prompt    += s.prompt_tokens
            total_completion += s.completion_tokens
            total_cost      += cost

        avg_total = round((total_prompt + total_completion) / total_requests, 1) if total_requests else 0.0

        return {
            "uptime_seconds": uptime_s,
            "totals": {
                "requests":          total_requests,
                "prompt_tokens":     total_prompt,
                "completion_tokens": total_completion,
                "total_tokens":      total_prompt + total_completion,
                "avg_total_tokens":  avg_total,
                "estimated_cost_usd": round(total_cost, 6),
            },
            "per_model": per_model,
            "note": "Costs are Groq list-price estimates — actual local Ollama cost is $0.",
        }


# Module-level singleton shared across the app
counter = TokenCounter()
