# AGL maintenance benchmark

Measures whether an LLM agent can make **correct changes to a large existing AGL codebase**, how often
it introduces **silent regressions**, how often its edits **fail mechanically**, and how many **tokens**
it spends, with and without AGL's agent tooling (`agl sig`, `agl context`).

## Files

| file | purpose |
|---|---|
| `gen_repo.py` | seeded generator of a synthetic business codebase (language-neutral model + AGL renderer + Python mirror of the semantics) |
| `tasks.py` | task generators, the hidden verifier and outcome classifier |
| `run.py` | agent runner, conditions, result files, `--self-test` |

## Generating a codebase

```
AGL_BIN=target/release/agl python3 bench/maint/gen_repo.py --modules 30 --seed 1 --out /tmp/x
```
Each module (`<domain>.<noun>`, e.g. `billing.invoice`) has a record, an enum with `match`-ing functions,
`Result`/`?` validation, `requires`/`ensures` contracts, an effect-free `rank` chain through the import
DAG, cross-module calls and ~10 `test` blocks; every 4th module has `with io` functions. Modules sit in
layers (up to 8) and import 1-2 modules from lower layers, so the graph is a DAG. `main.agl` imports every
module nobody else imports, so `agl check main.agl` loads the whole project. The generator asserts that
the result passes `agl check main.agl` and `agl test main.agl`.

Sizes (seed 1): 30 modules = 5.2k lines (244 tests; ~170 lines/module, above the 3-4k target, trim
`build_module` if you need less); 1000 modules = 173k lines, `agl check` 0.64 s, `agl test` 0.92 s.

## Tasks

```
python3 bench/maint/tasks.py --modules 30 --seed 1 --out /tmp/tasks --per-kind 3 --check-reference
```
Each task directory: `repo/` (what the agent sees), `task.md`, `verify.json`, `hidden/` (copied in only at
verification), `reference/` (a reference solution: the changed files). Kinds:

* `rename_fn`: rename `fee` in one module; it is called from 3-5 other modules and from tests.
* `add_variant`: add `Rush` to an enum with specified behaviour in 3 `match`es across modules.
* `add_effect`: make a deep `rank` print `rank N`; `with io` must be added up a chain of callers
  (~16 functions). Verified by running a program and comparing stdout.
* `fix_bug`: injected bug (wrong operator, inclusive/exclusive boundary, wrong validation, wrong sign)
  that fails an existing test; the instruction describes only the symptom.
* `change_signature`: add labelled `tax_pct: Int` to `fee`; existing callers must pass `tax_pct: 0`.

Reference solutions are produced by transforming the model and re-rendering, and expected values in hidden
tests come from the Python mirror (`Sem`), not from running the toolchain. `--check-reference` asserts every
reference verifies as `success` and every starting repo does not.

### Hard mode: `--hubs N`

On the default generator every module depends on one or two others, so a
change reaches about 3 modules however large the codebase is, and every
condition solves every task. `--hubs N` makes the first N modules shared core
modules that others depend on: about 25% of modules take a hub as their
primary dependency and 40% as their second. Task targets are then chosen
among the most-used functions (at least half the fan-in of the widest
candidate). At 300 modules with 6 hubs (`bench/hard.sh`), a rename or
signature change reaches 19-28 modules, a new variant 13 modules of `match`es,
and an added effect 44-53 functions. Without `--hubs` the tasks are
unchanged.

## Running

```
python3 bench/maint/run.py --tasks /tmp/tasks --condition tools --model claude-opus-5-5 \
    [--effort medium] [--limit N] [--agl-flags "--relax=labels"] [--max-turns 60] \
    [--max-tokens-per-task 1500000] [--jobs 4] [--save-transcripts]
python3 bench/maint/run.py --self-test      # offline, no API key
```
Conditions (the tools the agent gets):

| Condition | Tools |
|---|---|
| `plain` | `list_files`, `read_file`, `write_file`, `replace_in_file` (fails unless `old` matches exactly once), `agl_check`, `agl_test` |
| `tools` (default) | `plain` + `agl_sig`, `agl_context` |
| `edit` | `tools` + structural edits by definition name: `agl_users`, `agl_replace_definition`, `agl_add_definition`, `agl_delete_definition`, `agl_rename`, `agl_fix` |

The system prompt is the language card (`agl card`) plus short instructions. `--agl-flags` is appended to
every `agl` call, the agent's tools and the verifier alike, so `--agl-flags "--relax=labels"` runs the whole
task under the ablated rule. An edit tool that refuses an edit (exit code 3) counts as an edit failure, like a
`replace_in_file` whose `old` text does not match. Output: `bench/results/maint-<condition>-<model>-<ts>.{jsonl,json,md}`.

New conditions plug in through `CONDITIONS` (name -> extra tool names) and `EXTRA_TOOL_FACTORIES`
(functions `Env -> {name: Tool}`) in `run.py`. Ablation flags need no code change.

## Outcomes

Verification = `agl check main.agl` + all original tests (and at least as many as before, so deleting tests
fails) + hidden tests / hidden program output + task-specific textual checks (e.g. old name gone).

* `success`: all of the above pass.
* `compile_fail`: the agent stopped (said it was done) and the project does not type-check.
* `regression`: compiles, but original tests fail (visible to the agent through `agl_test`).
* `silent_regression`: compiles and original tests pass, but hidden tests / output / checks fail.
* `incomplete`: the agent hit the turn or token cap (or an API error) and the result is not a success.

Per task we record turns, tool calls by name, edit failures (failed `write_file`/`replace_in_file`), Usage
tokens, cost, seconds, and context tokens read (characters returned by `list_files`, `read_file`,
`agl_sig`, `agl_context`, divided by 4).

## Limitations

* Synthetic code is regular (every module has the same shape), which makes it easier than real code;
  names are unique per stem, so ambiguity of same-named functions in different modules is only partly tested.
* `add_effect` always targets the same chain for one seed; vary `--seed` for variety.
* Tests only see the public API chosen by the task; an agent that restructures freely may fail hidden tests
  although its behaviour is fine.
* Only AGL has a renderer. Python baseline: add `render_py(Module)` next to `render_agl` in `gen_repo.py`
  (the IR already carries calls, matches, `Result`/`?` as `Variant`/`Try`), swap the verifier's `agl` calls for
  `python3 -I -m unittest`/a runner on the hidden files, and add a `py` condition with `list/read/write/replace/run_tests`.
* The 1,000-module run only measures toolchain scaling; agent runs are intended for 30-100 modules.
