# Pilot results: Claude Haiku 5.5, 2026-12-05

The first full run of both benchmarks (`bench/pilot.sh`): Claude Haiku 5.5 at
effort `medium`, through Claude Code on a Claude subscription (`--via
claude-code`). The cost at API list prices was about $0.43. This is one seed
with small samples, so treat it as a check of the harness and a first
reading, not a result.

## Generation (150 HumanEval problems)

| | pass@1 | after compiler feedback | first-attempt compile rate | mean attempts | tokens per solved problem |
|---|---|---|---|---|---|
| AGL | 40.0% | **97.3%** | 40.0% | 1.67 | 9,462 |
| Python | 99.3% | 99.3% | 100% | 1.00 | 1,844 |

* Every first AGL attempt that compiled also passed its tests. All the first
  attempts that failed were rejected by the compiler, mostly for
  **E0201 unknown name** (253 diagnostics over all attempts) and
  **E0304 missing argument label** (162).
* The compiler's diagnostics and fixes repaired almost all of them: 146 of
  150 problems were solved within three attempts. The four left unsolved were
  HumanEval 47, 92, 116 and 145.
* The model has never seen AGL before, so the language card does all the
  teaching. Most of the token difference is the card in every request,
  plus the retries.

## Maintenance (10 tasks on a 30-module repository, 2 per kind)

| Condition | Success | Regressions | Turns | Tool calls | Tokens | Uncached input | Output |
|---|---|---|---|---|---|---|---|
| plain (files and `agl check`/`test`) | 10/10 | 0 | 65 | 212 | 1.18M | 260k | 33.0k |
| tools (+ `agl_sig`, `agl_context`) | 10/10 | 0 | 64 | 199 | 1.32M | 220k | 34.1k |
| edit (+ semantic edits, `agl_users`, `agl_rename`, `agl_fix`) | 10/10 | 0 | 63 | 151 | **1.03M** | **139k** | **26.5k** |

* Every condition solved every task, so at this size the tasks do not
  separate the conditions. Only cost does.
* The edit condition used 13% fewer tokens than plain overall. It used 46%
  less uncached input and 20% less output.
* The difference is largest on `rename_fn`: 211k tokens per task in plain
  and 29k with `agl_rename`, a 7x reduction.

## What this says for the next run

1. **Teach the card what the model gets wrong.** First-attempt failures are
   unknown names and missing labels. Results now keep each attempt's code and
   its diagnostics (`messages`), so the next run can show which names the
   model guesses, and the card can be fixed from that evidence.
2. **Make maintenance harder.** Use 300–1,000 modules with more callers per
   change, so that success rates differ between conditions, not only cost.
3. **Then run the ablations** (`--relax=...`, `--no-fixes`) and a stronger
   model.

Claude Code adds about 1,100 tokens of fixed context to every request, the
same in every condition. The absolute token counts are therefore a little
higher than they would be through the API, but the comparisons hold.

## Follow-up: fixing what the model got wrong (same day)

A second AGL run kept each attempt's diagnostics. It reproduced the pilot
(38.0% pass@1, 97.3% after feedback) and showed the cause: 234 of 351
diagnostics were an unimported `list`, `str`, `int` or `float`. Forty-four of
the 92 failed first attempts had no other error. The fixes were:

- **Language:** a prelude of pure core modules (`list`, `str`, `int`, `float`,
  `map`) that need no `use`. Modules with effects still need one.
- **Standard library:** ranges take `start`/`end`, which the model guessed in
  all 16 wrong-label errors, instead of `from`/`to`.
- **Compiler:** a fix for `True`/`False`.
- **Card:** the prelude, labels on your own functions, typed empty
  collections.

| AGL, Claude Haiku 5.5 | pass@1 | after feedback | failed first attempts | mean attempts | tokens per solved problem |
|---|---|---|---|---|---|
| before | 38.0% | 97.3% | 92 | 1.69 | 9,462 |
| after | **88.0%** | **98.7%** | 17 | 1.11 | 6,338 |

Python stays at 99.3%. Almost every remaining first-attempt error is
**E0304**: a missing argument label, mostly on the model's own helper
functions (51 of 55 diagnostics). That rule now accounts for most of AGL's
remaining gap. Whether labels earn their cost is the question the
`--relax=labels` ablation answers, ideally on the maintenance benchmark,
where labels are meant to pay off.

## Hard maintenance benchmark (300 modules, 6 hubs)

`bench/hard.sh`: each change reaches 13–28 modules (renames and signature
changes), 13 modules of `match`es (new variant) or 44–53 functions (added
effect). Claude Haiku 5.5, 10 tasks per condition.

| Condition | Success | Tokens | vs plain | Turns | Tool calls | Wall time |
|---|---|---|---|---|---|---|
| plain | 10/10 | 3.33M | | 86 | 419 | 392s |
| tools | 10/10 | 1.97M | −41% | 73 | 379 | 279s |
| edit | 10/10 | **0.91M** | **−73%** | 58 | 178 | 182s |

Tokens per task, by kind:

| Kind | plain | tools | edit | plain ÷ edit |
|---|---|---|---|---|
| rename_fn | 599k | 142k | 42k | 14× |
| add_effect | 642k | 466k | 90k | 7× |
| add_variant | 223k | 204k | 126k | 1.8× |
| change_signature | 180k | 150k | 170k | 1.1× |
| fix_bug | 24k | 25k | 28k | 1× |

* **Success stays at 100% even without AGL's tools.** The checker reports
  every place a wide change breaks (each unrenamed caller, each
  non-exhaustive `match`, each missing `with io`), so an agent that keeps
  running `agl check` until it is clean cannot miss a site. On these
  tasks, success measures the language as much as the agent.
* **The tools decide the cost.** Semantic edits cut tokens by 73% overall:
  14× on renames (`agl_rename`) and 7× on effects (`agl_fix` applies the
  checker's `with io` fixes). Signature changes gain little, because no
  tool adds an argument at every call site yet.
* Without hubs, a change reached 3 modules and the edit condition saved
  13%. The savings grow with the width of the change, which is the scaling
  claim the design makes.
