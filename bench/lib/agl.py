"""Thin wrapper around the `agl` binary for the benchmarks.

`AGL_BIN` overrides the binary; otherwise `target/release/agl` in this
repository is used (built on first use).
"""

from __future__ import annotations

import json
import os
import subprocess
from dataclasses import dataclass
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def agl_bin() -> str:
    env = os.environ.get("AGL_BIN")
    if env:
        return env
    exe = REPO / "target" / "release" / ("agl.exe" if os.name == "nt" else "agl")
    if not exe.exists():
        subprocess.run(["cargo", "build", "--release", "--quiet"], cwd=REPO, check=True)
    return str(exe)


@dataclass
class Run:
    code: int
    stdout: str
    stderr: str
    timed_out: bool = False

    def json_lines(self) -> list[dict]:
        out = []
        for line in self.stdout.splitlines():
            line = line.strip()
            if line.startswith("{"):
                try:
                    out.append(json.loads(line))
                except json.JSONDecodeError:
                    pass
        return out


def run(args: list[str], cwd: str | Path | None = None, timeout: float = 30.0, stdin: str | None = None) -> Run:
    try:
        p = subprocess.run([agl_bin(), *args], cwd=cwd, capture_output=True, text=True, timeout=timeout, input=stdin)
        return Run(p.returncode, p.stdout, p.stderr)
    except subprocess.TimeoutExpired as e:
        return Run(124, (e.stdout or b"").decode() if isinstance(e.stdout, bytes) else (e.stdout or ""),
                   "timed out", timed_out=True)


def check(path: str | Path, cwd: str | Path | None = None, extra: list[str] | None = None) -> tuple[bool, list[dict]]:
    """Type-check. Returns (ok, diagnostics as JSON objects)."""
    r = run(["check", str(path), "--json", *(extra or [])], cwd=cwd)
    diags = [d for d in r.json_lines() if d.get("kind") in ("diagnostic", "error")]
    return r.code == 0, diags


def test(path: str | Path, cwd: str | Path | None = None, timeout: float = 30.0,
         extra: list[str] | None = None) -> dict:
    """Run tests. Returns {"compiled", "passed", "failed", "results", "diagnostics", "timed_out"}."""
    r = run(["test", str(path), "--json", *(extra or [])], cwd=cwd, timeout=timeout)
    lines = r.json_lines()
    summary = next((l for l in reversed(lines) if l.get("kind") == "summary"), {})
    compiled = "passed" in summary
    return {
        "compiled": compiled,
        "passed": summary.get("passed", 0),
        "failed": summary.get("failed", 0),
        "results": [l for l in lines if l.get("kind") == "test"],
        "diagnostics": [l for l in lines if l.get("kind") in ("diagnostic", "error")],
        "timed_out": r.timed_out,
    }
