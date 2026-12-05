# AGL code-generation benchmark (HumanEval -> AGL)

Measures how well a model writes a correct AGL function from a doc comment and signature,
compared with the same task in Python. For every problem we record:

- **pass@1**: the first answer compiles and passes all tests.
- **pass after feedback**: with `--attempts K`, a program that does not compile gets the
  `agl check --json` diagnostics (code, message, source line, notes, suggested fix) back and may
  retry K-1 times. Test results are never shown; diagnostics located in the hidden tests are masked.
  A program that compiles but fails tests ends the problem.
- attempts used, diagnostic codes per attempt, tokens (`Usage`), cost, seconds.

## Run

```
cargo build --release
export AGL_BIN=$PWD/target/release/agl
python3 bench/gen/translate.py [--validate]          # regenerate problems/ (deterministic)
python3 bench/gen/run.py --reference                 # 15 hand-written AGL solutions, no API
python3 bench/gen/run.py --lang python --reference   # canonical Python solutions, no API
python3 bench/gen/run.py --self-test                 # offline end-to-end check (scripted model)
python3 bench/gen/run.py --lang agl --model claude-opus-5-5 --effort medium --attempts 3 --limit 20
python3 bench/gen/run.py --lang agl --ids 0 2 13 --agl-flags "--relax=labels,methods"   # ablations
python3 bench/gen/run.py --lang python --model claude-opus-5-5
```

Needs `ANTHROPIC_API_KEY` (or an `ant` profile) only for real model runs. Results go to
`bench/results/gen-<lang>-<model>-<timestamp>.{jsonl,json,md}`; `--jobs N` solves problems in parallel.
`--agl-flags` is passed verbatim to `agl check` and `agl test`.

## Layout

- `translate.py`: mechanical translator using Python `ast` (no LLM). `--validate` type-checks every
  prompt with a stub body plus its tests (needs `agl`); currently all pass.
- `problems/HumanEval_<n>/`: `prompt.agl` (doc + signature), `tests.agl`, `prompt.py`, `tests.py`; `problems/index.json`.
- `reference/HumanEval_<n>.agl`: 15 hand-written solutions (0 2 4 11 12 13 16 26 34 48 61 89 95 99 111).
- `run.py`: the harness. The AGL system prompt is `agl card` plus instructions; the answer is one ```agl block
  assembled as `module main` + merged `use` lines + code + tests in a temp `main.agl`. Python tests run with `python3 -I`.

## Translation coverage

Translated **150/164** problems (1019 of 1098 asserts in them; the rest are dropped asserts).
Skipped: tuple 8, helper_fn 4, any 1, uninferable_type 1 (HumanEval/87).

Only 26 prompts have complete type hints; for the other 124 the types are **inferred from the literals in the test
asserts** (Int+Float merge to Float, `None` makes Option, mixed types drop the assert). `index.json` marks each
problem `hinted` or `inferred`. Calls label every argument after the first; floats compare with
`float.abs(x - y) < 0.000001` (or the original epsilon); doctest examples in docstrings are translated to
`f(a, b: 2) == v` lines. camelCase names become snake_case; names that clash with keywords or std modules get a
`_value` suffix.

## Known limitations

- Inferred types may be narrower than the author intended (a parameter only ever tested with ints is `Int`).
- Dropped asserts: non-literal arguments (`"x" * 5`), `assert True`, comparisons the translator does not model.
- Problems with helper functions in the prompt, tuples, `Any`/`Union` are skipped, which biases toward simpler tasks.
- Docstring prose is kept verbatim and may mention Python idioms.
- The standard library gained 8 functions for this benchmark: `str.char_code`, `str.from_char_code`, `str.is_digit`,
  `str.is_alpha`, `str.is_upper`, `str.is_lower`, `int.div_floor`, `int.mod_floor`.
- Compile feedback is the only feedback; Python gets `py_compile` syntax errors as the analogue.
- HumanEval data is MIT licensed (`bench/data/HumanEval.LICENSE`); the generated problems derive from it.
