"""Model access for the AGL benchmarks.

One small layer over the Anthropic Python SDK, shared by the generation and
maintenance benchmarks:

* `Model.complete(system, user)`       - one request, text back.
* `Model.run_agent(system, user, tools)` - a manual tool-use loop with
  per-run token accounting, a turn cap and a token budget.

Every run records `Usage` (input, output, cache read/write tokens and
requests), so benchmarks can report tokens per *successful* task.

Offline use: pass `backend=ScriptedBackend([...])` to replay canned responses.
The harnesses use this in their self-tests, so they can be checked without an
API key.

Credentials: the SDK resolves `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` or an
`ant auth login` profile.
"""

from __future__ import annotations

import json
import time
from dataclasses import dataclass, field
from types import SimpleNamespace
from typing import Any, Callable

DEFAULT_MODEL = "claude-opus-5-5"
DEFAULT_EFFORT = "medium"

# Models that accept the server-side refusal fallback (`fallbacks: "default"`).
_FALLBACK_MODELS = {"claude-opus-5-5", "claude-sonnet-5-5", "claude-opus-5", "claude-fable-5-1", "claude-fable-5-2"}
_FALLBACK_BETA = "server-side-fallback-2026-07-01"

# USD per million tokens: (input, output, cache read). Cache writes bill at
# 1.25x input for the default 5-minute TTL.
PRICES = {
    "claude-opus-5-5": (4.00, 20.00, 0.20),
    "claude-sonnet-5-5": (2.00, 10.00, 0.10),
    "claude-haiku-5-5": (0.10, 0.50, 0.01),
    "claude-fable-5-2": (8.00, 40.00, 0.20),
}


class FatalAPIError(RuntimeError):
    """An API error no retry will fix (bad key, no permission, unknown model,
    invalid request). Runners stop the whole run on it instead of recording a
    failure for every remaining task."""


def _raise_if_fatal(e: Exception) -> None:
    try:
        import anthropic
    except ImportError:
        return
    fatal = (anthropic.AuthenticationError, anthropic.PermissionDeniedError, anthropic.NotFoundError, anthropic.BadRequestError)
    if isinstance(e, fatal):
        raise FatalAPIError(f"{type(e).__name__}: {e}") from e


@dataclass
class Usage:
    input_tokens: int = 0
    output_tokens: int = 0
    cache_read_tokens: int = 0
    cache_write_tokens: int = 0
    requests: int = 0

    def add_response(self, u: Any) -> None:
        self.requests += 1
        self.input_tokens += getattr(u, "input_tokens", 0) or 0
        self.output_tokens += getattr(u, "output_tokens", 0) or 0
        self.cache_read_tokens += getattr(u, "cache_read_input_tokens", 0) or 0
        self.cache_write_tokens += getattr(u, "cache_creation_input_tokens", 0) or 0

    def merge(self, other: "Usage") -> None:
        for k in self.__dataclass_fields__:
            setattr(self, k, getattr(self, k) + getattr(other, k))

    @property
    def total_tokens(self) -> int:
        return self.input_tokens + self.output_tokens + self.cache_read_tokens + self.cache_write_tokens

    def cost_usd(self, model: str) -> float | None:
        p = PRICES.get(model)
        if p is None:
            return None
        inp, out, read = p
        return (self.input_tokens * inp + self.cache_write_tokens * inp * 1.25
                + self.cache_read_tokens * read + self.output_tokens * out) / 1e6

    def to_dict(self) -> dict:
        d = {k: getattr(self, k) for k in self.__dataclass_fields__}
        d["total_tokens"] = self.total_tokens
        return d


@dataclass
class Tool:
    """A client-side tool. `run(input) -> (text, is_error)`."""
    name: str
    description: str
    input_schema: dict
    run: Callable[[dict], tuple[str, bool]]

    def spec(self) -> dict:
        return {"name": self.name, "description": self.description, "input_schema": self.input_schema}


@dataclass
class AgentResult:
    final_text: str
    stop: str  # end_turn | max_turns | budget | refusal | max_tokens | error
    turns: int
    tool_calls: list[dict] = field(default_factory=list)
    usage: Usage = field(default_factory=Usage)
    seconds: float = 0.0
    transcript: list[dict] = field(default_factory=list)
    error: str | None = None

    def to_dict(self, with_transcript: bool = False) -> dict:
        d = {
            "final_text": self.final_text, "stop": self.stop, "turns": self.turns,
            "tool_calls": self.tool_calls, "usage": self.usage.to_dict(),
            "seconds": round(self.seconds, 2), "error": self.error,
        }
        if with_transcript:
            d["transcript"] = self.transcript
        return d


def _block_to_dict(b: Any) -> dict:
    if isinstance(b, dict):
        return b
    if hasattr(b, "model_dump"):
        return b.model_dump(exclude_none=True)
    return dict(vars(b))


def _text_of(content: list) -> str:
    return "".join(getattr(b, "text", "") or "" for b in content if getattr(b, "type", None) == "text")


class Model:
    def __init__(self, model: str = DEFAULT_MODEL, effort: str | None = DEFAULT_EFFORT,
                 max_tokens: int = 16000, backend: Any = None):
        self.model = model
        self.effort = effort
        self.max_tokens = max_tokens
        if backend is None:
            import anthropic  # imported lazily so offline self-tests need no SDK
            backend = anthropic.Anthropic()
        self.backend = backend

    def _create(self, system: str, messages: list, tools: list[Tool] | None) -> Any:
        kw: dict[str, Any] = {
            "model": self.model,
            "max_tokens": self.max_tokens,
            "system": system,
            "messages": messages,
            # Cache the growing prefix (tools, system, conversation so far).
            "cache_control": {"type": "ephemeral"},
        }
        if tools:
            kw["tools"] = [t.spec() for t in tools]
        if self.effort:
            kw["output_config"] = {"effort": self.effort}
        if self.model in _FALLBACK_MODELS:
            kw["betas"] = [_FALLBACK_BETA]
            kw["fallbacks"] = "default"
        return self.backend.beta.messages.create(**kw)

    def complete(self, system: str, user: str) -> tuple[str, Usage, str]:
        """One request. Returns (text, usage, stop_reason)."""
        usage = Usage()
        try:
            r = self._create(system, [{"role": "user", "content": user}], None)
        except Exception as e:
            _raise_if_fatal(e)
            raise
        usage.add_response(r.usage)
        return _text_of(r.content), usage, r.stop_reason

    def run_agent(self, system: str, user: str, tools: list[Tool], max_turns: int = 40,
                  max_total_tokens: int | None = None, keep_transcript: bool = True) -> AgentResult:
        """Manual tool-use loop. Stops at end_turn, a refusal, the turn cap or the token budget."""
        by_name = {t.name: t for t in tools}
        messages: list = [{"role": "user", "content": user}]
        res = AgentResult(final_text="", stop="end_turn", turns=0)
        t0 = time.time()
        try:
            while True:
                if res.turns >= max_turns:
                    res.stop = "max_turns"
                    break
                if max_total_tokens is not None and res.usage.total_tokens >= max_total_tokens:
                    res.stop = "budget"
                    break
                r = self._create(system, messages, tools)
                res.turns += 1
                res.usage.add_response(r.usage)
                # Append the assistant turn unchanged (thinking blocks included).
                messages.append({"role": "assistant", "content": r.content})
                if r.stop_reason in ("refusal", "max_tokens"):
                    res.stop = r.stop_reason
                    res.final_text = _text_of(r.content)
                    break
                if r.stop_reason == "pause_turn":
                    continue
                uses = [b for b in r.content if getattr(b, "type", None) == "tool_use"]
                if not uses:
                    res.final_text = _text_of(r.content)
                    break
                results = []
                for u in uses:
                    tool = by_name.get(u.name)
                    inp = u.input if isinstance(u.input, dict) else {}
                    if tool is None:
                        out, is_err = f"unknown tool `{u.name}`", True
                    else:
                        try:
                            out, is_err = tool.run(inp)
                        except Exception as e:  # a tool bug must not end the run silently
                            out, is_err = f"tool error: {type(e).__name__}: {e}", True
                    res.tool_calls.append({"name": u.name, "input": inp, "is_error": is_err, "output_chars": len(out)})
                    results.append({"type": "tool_result", "tool_use_id": u.id, "content": out or "(no output)", "is_error": is_err})
                messages.append({"role": "user", "content": results})
        except Exception as e:  # transient API errors are recorded, not raised, so a sweep keeps going
            _raise_if_fatal(e)
            res.stop = "error"
            res.error = f"{type(e).__name__}: {e}"
        res.seconds = time.time() - t0
        if keep_transcript:
            res.transcript = [
                {"role": m["role"], "content": m["content"] if isinstance(m["content"], str)
                 else [_block_to_dict(b) for b in m["content"]]}
                for m in messages
            ]
        return res


# ---------------------------------------------------------------------------
# Offline backend for self-tests.

class ScriptedBackend:
    """Replays canned responses instead of calling the API.

    Each response is a dict: {"content": [blocks...], "stop_reason": "...",
    "usage": {...}} where blocks are {"type": "text", "text": ...} or
    {"type": "tool_use", "id": ..., "name": ..., "input": {...}}. `stop_reason`
    defaults to "tool_use" when a tool_use block is present, else "end_turn".
    A callable may be given instead of a dict: it receives the request kwargs.
    """

    def __init__(self, responses: list):
        self.responses = list(responses)
        self.requests: list[dict] = []
        self.beta = SimpleNamespace(messages=SimpleNamespace(create=self._create))

    def _create(self, **kw):
        self.requests.append(kw)
        if not self.responses:
            raise RuntimeError("ScriptedBackend: no responses left")
        r = self.responses.pop(0)
        if callable(r):
            r = r(kw)
        blocks = [SimpleNamespace(**b) for b in r.get("content", [])]
        has_tool = any(b.type == "tool_use" for b in blocks)
        stop = r.get("stop_reason", "tool_use" if has_tool else "end_turn")
        u = {"input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}
        u.update(r.get("usage", {}))
        return SimpleNamespace(content=blocks, stop_reason=stop, usage=SimpleNamespace(**u))


def _self_test() -> None:
    calls = []
    echo = Tool("echo", "Echo text.", {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
                lambda i: (calls.append(i) or i["text"], False))
    be = ScriptedBackend([
        {"content": [{"type": "tool_use", "id": "t1", "name": "echo", "input": {"text": "hi"}}]},
        {"content": [{"type": "text", "text": "done"}]},
    ])
    m = Model(backend=be)
    r = m.run_agent("sys", "go", [echo])
    assert r.stop == "end_turn" and r.final_text == "done" and r.turns == 2, r
    assert calls == [{"text": "hi"}]
    assert r.usage.requests == 2 and r.usage.input_tokens == 200
    assert be.requests[0]["fallbacks"] == "default" and be.requests[0]["output_config"] == {"effort": "medium"}
    assert be.requests[1]["messages"][2]["content"][0]["tool_use_id"] == "t1"
    json.dumps(r.to_dict(with_transcript=True))
    try:
        import anthropic, httpx2
        req = httpx2.Request("POST", "https://api.anthropic.com/v1/messages")
        bad = anthropic.AuthenticationError("invalid x-api-key", response=httpx2.Response(401, request=req), body=None)
        boom = ScriptedBackend([lambda kw: (_ for _ in ()).throw(bad)])
        try:
            Model(backend=boom).run_agent("s", "u", [echo])
            raise AssertionError("expected FatalAPIError")
        except FatalAPIError:
            pass
    except ImportError:
        pass
    print("llm.py self-test ok")


if __name__ == "__main__":
    _self_test()
