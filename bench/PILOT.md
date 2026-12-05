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
