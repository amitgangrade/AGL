"""Model access for the AGL benchmarks.

One small layer shared by the generation and maintenance benchmarks, with two
interchangeable implementations:

* `Model` calls the Claude API through the Anthropic Python SDK (needs
  `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` or an `ant auth login` profile).
* `ClaudeCodeModel` runs every request through Claude Code's headless mode
  (`claude -p`), so it uses whatever Claude Code is signed in with, such as a
  Claude subscription, and needs no API key.

Both offer:

* `complete(system, user)`          - one request, text back.
* `run_agent(system, user, tools)`  - a tool-use loop with per-run token
  accounting, a turn cap and a token budget.

`make_model(model, effort, via)` picks one (`via`: api, claude-code or auto).

Every run records `Usage` (input, output, cache read/write tokens and
requests), so benchmarks can report tokens per *successful* task.

Offline use: pass `backend=ScriptedBackend([...])` to replay canned responses.
The harnesses use this in their self-tests, so they can be checked without an
API key.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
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
    via = "api"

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
# Claude Code backend: the same interface, run through `claude -p`.

class _ToolServer:
    """A minimal MCP server (streamable HTTP, JSON responses) on 127.0.0.1
    that serves `Tool` objects from this process to one Claude Code run.

    Tool calls run one at a time, in this process, so the tools keep working
    on the same in-memory state as with the API backend. Every call is
    recorded the way `Model.run_agent` records it."""

    def __init__(self, tools: list[Tool]):
        self.tools = {t.name: t for t in tools}
        self.calls: list[dict] = []
        self._lock = threading.Lock()
        server = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *a):  # keep the benchmark output clean
                pass

            def _send(self, code: int, body: Any = None):
                data = b"" if body is None else json.dumps(body).encode()
                self.send_response(code)
                if body is not None:
                    self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_POST(self):
                try:
                    msg = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
                except json.JSONDecodeError:
                    return self._send(400, {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}})
                batch = msg if isinstance(msg, list) else [msg]
                out = [r for r in (server._handle(m) for m in batch if isinstance(m, dict)) if r is not None]
                if not out:
                    return self._send(202)
                self._send(200, out if isinstance(msg, list) else out[0])

            def do_GET(self):  # no server-initiated stream
                self._send(405)

            def do_DELETE(self):
                self._send(200)

        self._httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self._httpd.server_address[1]}/mcp"

    def __enter__(self):
        self._thread.start()
        return self

    def __exit__(self, *exc):
        self._httpd.shutdown()
        self._httpd.server_close()

    def _handle(self, m: dict) -> dict | None:
        if "id" not in m:  # a notification
            return None
        method, params = m.get("method"), m.get("params") or {}
        ok = lambda result: {"jsonrpc": "2.0", "id": m["id"], "result": result}  # noqa: E731
        if method == "initialize":
            return ok({"protocolVersion": params.get("protocolVersion", "2025-06-18"),
                       "capabilities": {"tools": {}}, "serverInfo": {"name": "bench", "version": "1"}})
        if method == "ping":
            return ok({})
        if method == "tools/list":
            return ok({"tools": [{"name": t.name, "description": t.description, "inputSchema": t.input_schema}
                                 for t in self.tools.values()]})
        if method == "tools/call":
            name, inp = params.get("name", ""), params.get("arguments") or {}
            tool = self.tools.get(name)
            with self._lock:
                if tool is None:
                    out, is_err = f"unknown tool `{name}`", True
                else:
                    try:
                        out, is_err = tool.run(inp)
                    except Exception as e:  # a tool bug must not end the run silently
                        out, is_err = f"tool error: {type(e).__name__}: {e}", True
                self.calls.append({"name": name, "input": inp, "is_error": is_err, "output_chars": len(out)})
            return ok({"content": [{"type": "text", "text": out or "(no output)"}], "isError": is_err})
        return {"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": f"method not found: {method}"}}


# API statuses no retry fixes: bad request, not signed in, no access, unknown model.
# 429 is included: after Claude Code's own retries it means the plan's usage limit.
_FATAL_STATUSES = {400, 401, 403, 404, 429}


class ClaudeCodeModel:
    """`Model`'s interface, run through Claude Code's headless mode.

    Each request is one `claude -p` process with Claude Code's built-in tools,
    settings, skills and MCP servers switched off and the benchmark's system
    prompt in place of Claude Code's. Agent tools are served to it over MCP
    from this process (`_ToolServer`), so the model sees them as
    `mcp__bench__<name>`; calls are recorded under their own names.

    Claude Code still adds about 1,100 tokens of fixed context to every
    request; it is the same for every task, language and condition."""

    via = "claude-code"

    def __init__(self, model: str = DEFAULT_MODEL, effort: str | None = DEFAULT_EFFORT,
                 exe: list[str] | None = None, timeout: float = 1800.0):
        self.model = model
        self.effort = effort
        self.timeout = timeout
        if exe is None:
            path = shutil.which("claude")
            if path is None:
                raise FatalAPIError("the `claude` command (Claude Code) is not on PATH")
            exe = [path]
        self.exe = exe

    def _argv(self, system_file: str, mcp_config: str | None) -> list[str]:
        a = [*self.exe, "-p", "--model", self.model, "--output-format", "stream-json", "--verbose",
             "--no-session-persistence", "--setting-sources", "", "--disable-slash-commands",
             "--strict-mcp-config", "--tools", "", "--system-prompt-file", system_file]
        if self.effort:
            a += ["--effort", self.effort]
        if mcp_config:
            a += ["--mcp-config", mcp_config, "--allowedTools", "mcp__bench"]
        return a

    def _run(self, system: str, user: str, tools: list[Tool] | None, max_turns: int | None,
             max_total_tokens: int | None) -> tuple[dict, _ToolServer | None]:
        """One `claude -p` run. Watches its event stream and stops it at the
        turn cap or token budget, checked where the API loop checks them:
        after tool results, before the next request."""
        st: dict[str, Any] = {"ids": [], "usage": {}, "texts": {}, "transcript": [], "result": None, "killed": None}
        server = _ToolServer(tools) if tools else None
        with tempfile.TemporaryDirectory(prefix="cc-") as d, (server or _Null()):
            sys_file = os.path.join(d, "system.md")
            with open(sys_file, "w") as f:
                f.write(system)
            cfg = None
            if server:
                cfg = os.path.join(d, "mcp.json")
                with open(cfg, "w") as f:
                    json.dump({"mcpServers": {"bench": {"type": "http", "url": server.url}}}, f)
            p = subprocess.Popen(self._argv(sys_file, cfg), cwd=d, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE, text=True)
            err: list[str] = []
            threading.Thread(target=lambda: err.append(p.stderr.read()), daemon=True).start()

            def stop(reason: str):
                if st["killed"] is None:
                    st["killed"] = reason
                p.kill()

            timer = threading.Timer(self.timeout, stop, args=("timeout",))
            timer.start()
            try:
                p.stdin.write(user)
                p.stdin.close()
                for line in p.stdout:
                    if st["killed"]:  # ignore output already buffered when the run was stopped
                        break
                    try:
                        ev = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    kind = ev.get("type")
                    if kind == "assistant":
                        msg = ev.get("message") or {}
                        mid = msg.get("id") or f"m{len(st['ids'])}"
                        if mid not in st["usage"]:
                            st["ids"].append(mid)
                        st["usage"][mid] = msg.get("usage") or {}
                        st["texts"][mid] = st["texts"].get(mid, "") + "".join(
                            b.get("text", "") for b in msg.get("content", []) if b.get("type") == "text")
                        st["transcript"].append({"role": "assistant", "content": msg.get("content", [])})
                    elif kind == "user":
                        st["transcript"].append({"role": "user", "content": (ev.get("message") or {}).get("content", [])})
                        if max_turns is not None and len(st["ids"]) >= max_turns:
                            stop("max_turns")
                        elif max_total_tokens is not None and _sum_usage(st["usage"].values()).total_tokens >= max_total_tokens:
                            stop("budget")
                    elif kind == "result":
                        st["result"] = ev
                p.wait()
            finally:
                timer.cancel()
                if p.poll() is None:
                    p.kill()
                    p.wait()
            st["stderr"] = "".join(err)[-2000:]
        return st, server

    def _usage(self, st: dict) -> Usage:
        u = _sum_usage(st["usage"].values())
        r = st["result"]
        if r and not st["killed"] and r.get("usage"):  # the run's own total, when it finished
            requests = u.requests
            u = Usage()
            u.add_response(SimpleNamespace(**r["usage"]))
            u.requests = max(requests, 1)
        return u

    @staticmethod
    def _error(st: dict) -> str | None:
        """None if the run finished cleanly; else an error message. Raises
        FatalAPIError for errors that would fail every remaining task too."""
        r = st["result"]
        if st["killed"] in ("max_turns", "budget"):
            return None
        if st["killed"] == "timeout":
            return "timeout"
        if r is None:
            text = st.get("stderr", "").strip()
            if any(s in text.lower() for s in ("not logged in", "/login", "invalid api key", "authentication")):
                raise FatalAPIError(f"Claude Code is not signed in: {text[-300:]}")
            return f"claude exited without a result: {text[-300:]}"
        if r.get("is_error"):
            status = r.get("api_error_status")
            msg = f"{status or r.get('subtype')}: {r.get('result') or r.get('errors')}"
            if status in _FATAL_STATUSES or "usage limit" in str(r.get("result", "")).lower():
                raise FatalAPIError(msg)
            return msg
        return None

    def complete(self, system: str, user: str) -> tuple[str, Usage, str]:
        st, _ = self._run(system, user, None, None, None)
        err = self._error(st)
        if err:
            raise RuntimeError(err)
        r = st["result"] or {}
        return r.get("result") or "", self._usage(st), r.get("stop_reason") or "end_turn"

    def run_agent(self, system: str, user: str, tools: list[Tool], max_turns: int = 40,
                  max_total_tokens: int | None = None, keep_transcript: bool = True) -> AgentResult:
        t0 = time.time()
        st, server = self._run(system, user, tools, max_turns, max_total_tokens)
        res = AgentResult(final_text="", stop="end_turn", turns=len(st["ids"]),
                          tool_calls=server.calls if server else [], usage=self._usage(st))
        err = self._error(st)
        r = st["result"] or {}
        if st["killed"] in ("max_turns", "budget"):
            res.stop = st["killed"]
        elif err:
            res.stop, res.error = "error", err
        elif r.get("stop_reason") in ("refusal", "max_tokens"):
            res.stop = r["stop_reason"]
        res.final_text = r.get("result") or (st["texts"].get(st["ids"][-1], "") if st["ids"] else "")
        res.seconds = time.time() - t0
        if keep_transcript:
            res.transcript = [{"role": "user", "content": user}, *st["transcript"]]
        return res


class _Null:
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        pass


def _sum_usage(usages) -> Usage:
    u = Usage()
    for x in usages:
        u.add_response(SimpleNamespace(**x))
    return u


def make_model(model: str = DEFAULT_MODEL, effort: str | None = DEFAULT_EFFORT, via: str = "auto"):
    """`via`: "api" (Anthropic SDK and an API key), "claude-code" (`claude -p`,
    e.g. on a Claude subscription) or "auto" (the API when a key is set, else
    Claude Code when it is installed)."""
    if via == "auto":
        has_key = os.environ.get("ANTHROPIC_API_KEY") or os.environ.get("ANTHROPIC_AUTH_TOKEN")
        via = "api" if has_key or not shutil.which("claude") else "claude-code"
    if via == "claude-code":
        return ClaudeCodeModel(model, effort)
    if via == "api":
        return Model(model, effort)
    raise ValueError(f"unknown backend {via!r}: use api, claude-code or auto")


# A stand-in for `claude -p` used by the self-test: it connects to the MCP
# server from --mcp-config like Claude Code does, calls one tool, and prints
# the stream-json events Claude Code prints.
_FAKE_CLAUDE = r'''
import json, sys, urllib.request
a = sys.argv
cfg = a[a.index("--mcp-config") + 1] if "--mcp-config" in a else None
prompt = sys.stdin.read()
def ev(**k): print(json.dumps(k), flush=True)
u = {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 0}
ev(type="system", subtype="init", tools=[])
if cfg:
    url = json.load(open(cfg))["mcpServers"]["bench"]["url"]
    def rpc(i, method, params=None):
        body = {"jsonrpc": "2.0", "method": method, "params": params or {}}
        if i is not None: body["id"] = i
        req = urllib.request.Request(url, json.dumps(body).encode(), {"Content-Type": "application/json"})
        with urllib.request.urlopen(req) as r:
            data = r.read()
            return json.loads(data) if data else None
    assert rpc(1, "initialize", {"protocolVersion": "2025-06-18"})["result"]["capabilities"] == {"tools": {}}
    assert rpc(None, "notifications/initialized") is None
    names = [t["name"] for t in rpc(2, "tools/list")["result"]["tools"]]
    for turn in range(3):
        ev(type="assistant", message={"id": f"msg{turn}", "content": [{"type": "tool_use", "id": f"t{turn}", "name": "mcp__bench__" + names[0], "input": {"text": prompt}}], "usage": u})
        out = rpc(3 + turn, "tools/call", {"name": names[0], "arguments": {"text": prompt}})["result"]
        ev(type="user", message={"content": [{"type": "tool_result", "tool_use_id": f"t{turn}", "content": out["content"]}]})
ev(type="assistant", message={"id": "final", "content": [{"type": "text", "text": "done:" + prompt}], "usage": u})
if "--model" in a and a[a.index("--model") + 1] == "bad":
    ev(type="result", subtype="success", is_error=True, api_error_status=404, result="no such model")
    sys.exit(1)
ev(type="result", subtype="success", is_error=False, result="done:" + prompt, stop_reason="end_turn", num_turns=4,
   usage={"input_tokens": 40, "output_tokens": 20, "cache_read_input_tokens": 400, "cache_creation_input_tokens": 0})
'''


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
    _self_test_claude_code(echo, calls)
    print("llm.py self-test ok")


def _self_test_claude_code(echo: Tool, calls: list) -> None:
    with tempfile.TemporaryDirectory() as d:
        fake = os.path.join(d, "fake_claude.py")
        with open(fake, "w") as f:
            f.write(_FAKE_CLAUDE)
        exe = [sys.executable, "-I", fake]
        cc = ClaudeCodeModel("claude-haiku-5-5", "medium", exe=exe)
        argv = cc._argv("sys.md", "mcp.json")
        assert argv[argv.index("--tools") + 1] == "" and argv[argv.index("--effort") + 1] == "medium"
        assert "--strict-mcp-config" in argv and argv[argv.index("--allowedTools") + 1] == "mcp__bench"

        text, u, stop = cc.complete("sys", "hello")
        assert (text, stop, u.input_tokens, u.cache_read_tokens) == ("done:hello", "end_turn", 40, 400), (text, stop, u)

        calls.clear()
        r = cc.run_agent("sys", "hi", [echo])
        assert r.stop == "end_turn" and r.final_text == "done:hi" and r.turns == 4, r
        assert calls == [{"text": "hi"}] * 3 and [c["name"] for c in r.tool_calls] == ["echo"] * 3
        assert r.usage.input_tokens == 40 and r.usage.requests == 4

        r = cc.run_agent("sys", "hi", [echo], max_turns=2)
        assert r.stop == "max_turns" and r.turns == 2 and r.usage.input_tokens == 20, r
        r = cc.run_agent("sys", "hi", [echo], max_total_tokens=100)
        assert r.stop == "budget" and r.turns == 1, r

        try:
            ClaudeCodeModel("bad", None, exe=exe).complete("s", "u")
            raise AssertionError("expected FatalAPIError")
        except FatalAPIError as e:
            assert "404" in str(e)


if __name__ == "__main__":
    _self_test()
