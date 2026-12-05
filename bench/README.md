# AGL evaluation harness

AGL's design is a set of claims about what helps LLMs maintain very large
codebases ([docs/DESIGN.md](../docs/DESIGN.md) §9). This directory tests them.

| Benchmark | Question | Directory |
|---|---|---|
| Generation | Can a model write correct AGL from the language card alone, and how fast does compiler feedback repair its mistakes? Compared with Python on the same HumanEval problems. | [`gen/`](gen/) |
| Maintenance | Can an agent make correct changes to a large existing AGL codebase (rename an API, add an enum variant, add an effect, change a signature, fix a bug) without silent regressions, and what does it cost in tokens, with and without AGL's tools? | [`maint/`](maint/) |
| Rule ablations | Does each language rule earn its place? Re-run either benchmark with one rule switched off. | flags below |

## Setup

```bash
pip install -r bench/requirements.txt
```

```bash
cargo build --release
```

The runners reach Claude in one of two ways, chosen with `--via`:

| `--via` | How | Needs |
|---|---|---|
| `api` | The Claude API, through the official Python SDK | `ANTHROPIC_API_KEY` (or an `ant auth login` profile) |
| `claude-code` | Claude Code's headless mode (`claude -p`), one process per request | Claude Code signed in, for example on a Claude subscription |
| `auto` (default) | `api` when a key is set, otherwise `claude-code` | |

Through Claude Code, the benchmark's system prompt replaces Claude Code's, and
its built-in tools, settings, skills and MCP servers are switched off. The
maintenance agent's tools are served to it over MCP from the runner, so it sees
them as `mcp__bench__<name>`. Claude Code still adds about 1,100 tokens of fixed
context to every request; it is the same for every task, language and
condition, so comparisons between them hold, but absolute token counts are a
little higher than through the API. Runs count against the plan's usage
limits, and the cost in result files is the API list-price equivalent.

The default model is `claude-opus-5-5` at effort `medium`; pass `--model` and
`--effort` to change them. Every result file records tokens and cost, so runs
can be compared on *tokens per solved task*, not tokens per request.

To run both benchmarks once (Claude Haiku 5.5 by default, an estimated $1–3 at API prices):

```bash
bench/pilot.sh
```

`LIMIT=3 bench/pilot.sh` is a smoke run, and `MODEL=claude-sonnet-5-5 bench/pilot.sh` changes the model.
The first pilot's results are in [PILOT.md](PILOT.md).
A run stops at the first error that no retry can fix (an invalid key, an unknown model, a used-up
plan limit). Transient API errors are counted apart from task outcomes.

Each benchmark has an offline `--self-test` that replays scripted model
responses, so the harness itself can be checked without an API key or cost.

## Rule ablations

`agl check` and `agl test` accept evaluation-only flags, which both benchmarks
pass through with `--agl-flags`:

| Flag | Rule switched off | Diagnostics no longer reported |
|---|---|---|
| `--relax=labels` | arguments after the first must be labelled | E0304 |
| `--relax=methods` | no method calls; `xs.len()` resolves to `list.len(xs)` | E0344, E0342, E0350 |
| `--relax=shadowing` | locals may not shadow | E0502 |
| `--relax=naming` | enforced snake_case / UpperCamelCase | E0501 |
| `--relax=effects` | effects must be declared | E0401, E0403 |
| `--relax=all` | all of the above | |
| `--no-fixes` | diagnostics carry machine-applicable fixes | (fixes are stripped) |

An ablation run keeps the same prompt and language card, so the measured
difference is the effect of the rule on the model's success and repair loop.

## Layout

```
bench/
  lib/llm.py     model client (API or Claude Code): one-shot calls, a tool-use agent loop, token and cost accounting, scripted backend
  lib/agl.py     wrapper around the agl binary (check/test with JSON output)
  data/          HumanEval (MIT license)
  gen/           generation benchmark
  maint/         maintenance benchmark
  results/       run outputs (not committed)
```
