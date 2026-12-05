# AGL: a language designed for LLMs to write and maintain very large codebases

*Design rationale, research basis, and roadmap. Version 0.1, December 2026.*

> **Goal.** Make it easy for language models to write *and keep maintaining*
> codebases of hundreds of millions of lines, running on Windows, Linux, macOS,
> iOS and Android. Human readability is welcome but not a design driver.

---

## 0. Summary

Most languages were designed for a human who holds a mental model of the whole
program, reads code slowly and carefully, and remembers the project's history.
An LLM working on a large codebase is the opposite case. It sees a small window
of the code at a time. It has no memory between sessions. It knows mainstream
languages very well and new ones poorly. And it works best when a machine checks
its work and gives precise feedback.

AGL follows one idea: **every fact an agent needs in order to make a correct edit
should be stated locally, checkable by the compiler, and retrievable by name.**
In practice that means:

1. **The signature is the contract.** Types, effects (`with io + net`), pre- and
   postconditions, and docs live in the signature. An agent can use any function
   without reading its body, and `agl sig` prints exactly this layer.
2. **One way to write each thing.** There is no shadowing, overloading, implicit
   conversion, method dispatch, inheritance, macro system, null, exceptions, default
   argument or global mutable state. Naming style is enforced, not suggested.
3. **Every name resolves to exactly one definition, findable by text search.**
   Module `a.b.c` is the file `a/b/c.agl`. Imports are explicit. Every call
   names the function it calls (`list.len(xs)`, never `xs.len()`).
4. **The compiler is the agent's pair programmer.** Errors carry stable codes,
   JSON output, exact spans and machine-applicable fixes. The compiler recognizes
   and corrects habits carried over from other languages: `String`, `&&`, `null`,
   `xs.len()`, missing effects, missing labels.
5. **Scale by construction.** Modules form a DAG. Interfaces are separate from
   bodies. Inference never crosses a function boundary. The blast radius of any
   change can be computed (`agl context` lists the users of a definition).
6. **Portable, defined semantics.** There is no undefined behaviour, integer
   arithmetic is checked, values are immutable and reference counted, and the
   runtime is small. AGL compiles to C, LLVM or WASM, so it reaches every major
   platform, including iOS, which forbids JIT compilation.

This repository contains the specification, a compact *language card* for
prompts, and a working reference toolchain (`agl`): parser, type and effect
checker, interpreter, test runner and agent tooling, written in Rust.

---

## 1. What goes wrong when LLMs maintain large codebases

The design follows from documented failure modes. Each finding below states what
the evidence says and what AGL does about it.

### 1.1 Type and interface errors dominate, not syntax
In an analysis of LLM-generated TypeScript, **about 94% of compilation errors
were type-check failures and only about 6% were syntax errors** [1]. Constraining
decoding with the type system cut compilation errors by more than half in [1]. A 2026 replication, however, found that
unconstrained decoding can still produce more *functionally correct* code when the
constraint and the model's distribution are misaligned [2].

**Consequence for AGL:** the type system is the main correctness tool, so it must
be precise and must apply at every module boundary. Types are also kept simple
enough that checking them, or constraining generation with them, does not fight
the model's priors. AGL has algebraic data types, generics and effects. It has no
lifetimes, type classes or type-level computation.

### 1.2 At repository scale, failures are about context, not syntax
Studies of repository-level generation trace hallucinations to *project-context
conflicts* and limited repository awareness [3]. Models often fail to use the
repository's existing dependencies and APIs correctly, even when the generated code
runs [4], and they fail to call the relevant cross-file API [5]. *Schematic
hallucinations* (type mismatches, signature violations, architectural
inconsistencies) are a separate class from logical errors [6].

**Consequence:** a wrong guess about an API should be impossible, or at least a
compile error with a fix. The information needed to call an API correctly
(parameter names, types, effects, contracts) must be cheap to retrieve and small.
AGL makes the *signature layer* a first-class artifact (`agl sig`) and builds
*context packs* (`agl context`). These contain a definition, the signatures of
everything it references, and its callers.

### 1.3 Long contexts degrade; whole-unit retrieval works better
Code reasoning shows a strong *lost-in-the-middle* effect. On some tasks accuracy
drops by up to ~90% when the relevant code sits in the middle of the context [7],
extending the original natural-language finding [8]. The same study finds that
models retrieve **whole functions** much better than individual lines [7].

**Consequence:** the unit of retrieval and editing should be a whole definition.
Agents should load small, dense, relevant context rather than whole files. AGL
puts all `use` lines first, makes every definition self-describing, and has the
toolchain produce minimal context packs.

### 1.4 Edits fail mechanically
Text-diff editing formats fail when the model's "search" text does not exactly
match the file. Whitespace and indentation drift are the classic cause, and
editing tools carry heuristics specifically to repair LLM indentation errors [9].

**Consequence:** indentation is never significant in AGL. Statements end at
newlines (Go style) or `;`. Code has one canonical form (enforced naming now; an
`agl fmt` canonical printer is on the roadmap), and definitions are named anchors
for structural edits ("replace `fn take`") instead of fragile text spans.

### 1.5 Compiler feedback is the strongest learning signal, especially for new languages
Iterating against compiler errors is an effective repair loop for Rust [10], and
models handle raw diagnostics well [11]. In a strict functional language (Idris),
GPT-5 solved only 22 of 56 exercises zero-shot. **Iterating with compiler
feedback was a much stronger signal than natural-language prompting** [12].

**Consequence:** diagnostics are part of the language design, not an afterthought.
Each one has a stable code, an exact span, a short explanation (`agl explain`),
JSON output, and a machine-applicable `fix` when the intent is clear.

### 1.6 Verifier-in-the-loop works
With a verifier providing feedback, current models produced correct Dafny
annotations for 98.2% of programs within a few repair iterations [13]. Benchmarks
for "vericoding" (generating verified code from formal specifications) are emerging
[14].

**Consequence:** specifications belong *in* the language. AGL has `requires` and
`ensures` clauses on every function and `test` blocks next to the code. Today they
are checked at runtime and blame the right party (caller or callee). The same
syntax is designed to be checked statically with an SMT backend later. The
specification records the *intent*, which is exactly what a future agent maintaining
code it did not write is missing.

### 1.7 New languages start at a disadvantage
This is the biggest risk for any new language aimed at LLMs. Low-resource languages
perform markedly worse. Documentation and in-context examples help but do not close
the gap [15][16][17]. Models also drift toward syntactically similar high-resource
languages ("programming language confusion", e.g. C#↔Java), which introduces subtle
errors [18]. They strongly default to Python [19].

**Consequence (several mitigations):**
- **Familiar surface syntax.** It is drawn from Rust, Swift, Kotlin, TypeScript and
  Python so existing knowledge transfers: `fn`, `let`, `match`, `if`/`else` as
  expressions, `Option`/`Result`, `?`, and `and`/`or`/`not`.
- **A tiny language.** The whole language fits in a ~1,500-token *language card*
  (`agl card`) that can sit in every prompt.
- **Accept-and-correct diagnostics for habits from other languages:** `String`→`Str`,
  `&&`→`and`, `!x`→`not x`, `null`→`None`, `xs.len()`→`list.len(xs)`,
  `println`→`io.print`, `camelCase`→`snake_case`. Each comes with a fix.
- **Training data generation** (roadmap): translate validated programs from
  high-resource languages into AGL, as MultiPL-T does for low-resource languages [15].

### 1.8 Types help maintenance more than first-draft generation
MultiPL-E found mixed or limited effects of type annotations on *small,
self-contained* generation benchmarks [20]. That nuance matters. AGL's bet is that
types pay off when *checking and navigating large systems* (§1.1–1.3), not when
writing a ten-line function. For that reason annotations are required only on
signatures, and inside bodies inference is local, as in MoonBit's
LLM-oriented design [21].

### 1.9 Effects visible in types enable reasoning from signatures
Koka shows that tracking effects in function types makes side effects visible in
the signature. A function typed without `exn` can never throw, and so on [22].

**Consequence:** AGL has a deliberately small, closed set of effects (`io`, `fs`,
`net`, `time`, `rand`, `env`, `async`, `ffi`). Effects are declared and never
inferred at the top level. A missing effect is an error that comes with a fix. An
agent can see from a signature that `price(order)` cannot touch the network.

### 1.10 Content-addressed code makes huge codebases tractable
Unison identifies definitions by the hash of their content, so names become
metadata, renames become cheap, and incremental compilation is perfect [23].

**Consequence:** AGL keeps plain-text files, because LLMs, git and review tools
work on text. The compiler, however, hashes *interfaces* and *definitions* so that
work is cached and invalidated at definition granularity (roadmap §5).

### 1.11 Token efficiency matters but correctness matters more
Verbose syntax and type annotations consume context [24]. AGL keeps the syntax
lean: no semicolons, no `return` needed, inference inside bodies, and one-word
keywords that tokenize as single tokens. Where clarity and brevity conflict,
**clarity wins at boundaries** (signatures, argument labels) and **brevity wins
inside bodies**.

---

## 2. Design principles

| # | Principle | Concretely |
|---|-----------|-----------|
| P1 | **Local reasoning** | A signature states types, effects, contracts and docs. No global inference, no implicit context, no ambient mutable state. |
| P2 | **One canonical way** | No shadowing, overloading, implicit conversions, operator overloading, methods, inheritance, macros, default args or tuples. Naming style is enforced. |
| P3 | **Names are addresses** | `a.b.c` ↔ `a/b/c.agl`. Explicit imports, all `use` lines first. Calls name their target statically. Greppable by construction. |
| P4 | **Compiler as collaborator** | Stable codes, JSON, exact spans, machine-applicable fixes, synonyms from other languages, `agl explain`. |
| P5 | **Familiar surface, strict core** | Mainstream syntax so knowledge transfers; strict semantics so mistakes surface at compile time. |
| P6 | **Simple, strong types** | ADTs, generics, effects, `Option`/`Result`. No lifetimes, no null, no exceptions. |
| P7 | **Specifications travel with code** | `requires`/`ensures`/`test`, checked at runtime now and statically later. Failures blame caller or callee. |
| P8 | **Scale by construction** | A module DAG, interface/implementation separation, hashing per definition, computable blast radius. |
| P9 | **Structural edits** | Definitions are the unit of retrieval and change. Whitespace-insensitive. Canonical form. |
| P10 | **Portable, defined semantics** | No undefined behaviour, checked arithmetic, immutable values with reference counting, deterministic evaluation apart from declared effects. |

---

## 3. Features and the failure each one prevents

| Feature | Failure it prevents | Evidence |
|---|---|---|
| Explicit parameter and return types; local inference only | Signature hallucination; type errors far from their cause | [1][6][21] |
| Declared effects (`with io + net`) | Hidden side effects; unsafe edits to "pure" code | [22] |
| `requires` / `ensures` contracts | Lost intent; silent semantic drift during maintenance | [13][14] |
| Labels required after the first argument | Swapped arguments of the same type; unreadable call sites | [6] |
| No methods: `list.len(xs)` | Ambiguous dispatch; "which `len`?"; ungreppable callers | [3][4] |
| Module path = file path; explicit imports | Hallucinated or misplaced dependencies; slow navigation | [3][4][5] |
| No shadowing; enforced naming | Stale-variable bugs; inconsistent generations | P2 |
| Exhaustive `match` (explicit arms preferred) | Adding a variant silently breaks old code | P2 |
| Immutable values, `with` updates; unused values are errors | Aliasing bugs; dropped results of `push`/`set` | P10 |
| `Option`/`Result` and `?`; no null or exceptions | Unhandled failure paths invisible in signatures | [22] |
| Newline-terminated, indentation-insensitive grammar | Whitespace-related edit failures | [9] |
| Stable error codes + JSON + fixes + synonyms | Slow repair loops in an unfamiliar language | [10][11][12][18] |
| `agl sig` / `agl context` | Context dilution in long prompts | [7][8] |
| Import DAG (cycles rejected) | Unbounded recompilation and reasoning scope | §5 |

---

## 4. The language in one page

See [`LANGUAGE_CARD.md`](LANGUAGE_CARD.md) for the prompt-sized reference and
[`SPEC.md`](SPEC.md) for the full specification. A representative excerpt:

```
module inventory.stock

use std.map
use inventory.errors.{StockError}

/// Remove `qty` units of `sku`; fails when the item is unknown or short.
pub fn take(inv: Inventory, sku: Str, qty: Int) -> Result[Inventory, StockError]
  requires qty > 0
{
  let available = match map.get(inv.levels, key: sku) {
    Some(n) => n
    None => return Err(StockError.UnknownItem(sku))
  }
  if available < qty {
    return Err(StockError.Insufficient(sku: sku, wanted: qty, available: available))
  }
  Ok(inv with { levels: map.set(inv.levels, key: sku, value: available - qty) })
}
```

Reading only the signature, an agent knows that `take` is pure (no `with`), can
fail only with a `StockError`, and must be given a positive quantity. It knows
`map.get` returns an `Option`, so `None` must be handled. It also knows where
`StockError` is defined: `inventory/errors.agl`.

---

## 5. Architecture for hundreds of millions of lines

The prototype implements the language and the agent tooling. The items below
describe how the toolchain scales. They follow from the language rules, which
were chosen to make them possible.

1. **Module DAG and separate interfaces.** Imports cannot form cycles (E0210). Each
   module's *interface* is its public signatures, types, effects and contracts,
   exactly what `agl sig` prints. A module is checked against the interfaces of its
   imports only. Because inference never crosses a function boundary, **editing a
   body never invalidates any other module**. Editing an interface invalidates only
   its direct importers, and only when the interface hash changes.
2. **Hashing per definition.** Every definition is hashed after name resolution, in
   the style of Unison [23]. Hashes key the build cache and select tests: run only
   the tests whose dependency closure changed. They also give semantic diffs, where a
   rename is a rename rather than a thousand-line diff.
3. **A queryable codebase index.** The compiler already records every definition's
   dependencies (`Checked.deps`). An index server exposes these queries: *signature
   of X*, *users of X*, *effects reachable from X*, *contracts mentioning X*, and
   *context pack for editing X*. Agents query instead of reading files, which
   directly addresses context dilution [7].
4. **Structural edit API** (roadmap). Operations such as `replace-def`, `add-variant`,
   `rename` and `move-def` act on named definitions. They are checked atomically,
   and `rename` and `move-def` update every reference across the DAG.
5. **First-class API migration** (roadmap). `@deprecated(replace: "new_fn(x, y: z)")`
   attaches a machine-applicable rewrite to an API change, so a change to a core
   library can be rolled out over 10⁸ lines mechanically. Because every call site
   names its target statically, the rewrite is exact.
6. **Effect budgets per package** (roadmap). A package manifest declares the effects
   its code may use (for example `effects = [io, net]`). An agent editing a package
   cannot introduce new capabilities without a reviewed manifest change. This works
   as a sandbox at the language level.
7. **Determinism.** Hermetic builds and deterministic evaluation (apart from
   declared effects) make test results and caches reproducible across a fleet of
   agents.

---

## 6. Cross-platform strategy

```
 .agl ──► parse ──► resolve/type/effect check ──► AGL IR (typed, monomorphized, SSA)
                                                      │
               ┌───────────────┬──────────────────────┼─────────────────┐
               ▼               ▼                      ▼                 ▼
         interpreter       C11 backend          LLVM backend       WASM backend
        (today: dev,     (Windows/MSVC,        (optimized          (web, plugins,
         tests, REPL)    Linux, macOS, iOS,     native)             sandboxes)
                         Android NDK)
```

- **Reference interpreter (implemented).** It is written in Rust, so it runs
  wherever Rust runs, including embedded as a library in iOS and Android apps. It
  defines the semantics that the other backends must match.
- **C11 backend (next).** Portable C is the shortest path to every platform's
  native toolchain, an approach Nim and V use [25]. iOS requires ahead-of-time
  compilation (no JIT), which C satisfies naturally.
- **Memory model.** Values are immutable and reference counted, using
  Perceus-style precise RC with reuse analysis (as in Koka). A unique value is
  updated in place, so `xs = list.push(xs, item: x)` is O(1) amortized once
  compiled. This approach has no GC pauses on mobile and is compatible with
  Swift/ARC. LLMs struggle with borrow checking (a whole research line exists on
  fixing Rust compile errors [10]); AGL avoids the problem with value semantics.
- **Concurrency.** Immutable values make data races impossible by construction.
  The `async` effect marks code that can suspend, and structured concurrency
  scopes tasks.
- **FFI and UI.** The `ffi` effect marks foreign calls. Bindings are generated for
  the C ABI, Swift and Kotlin/JNI. AGL first targets the *core* of an application
  (domain logic, services, data, agents), embedded behind native UI shells, the way
  Kotlin Multiplatform and Rust cores are deployed today. A declarative UI library
  rendering through platform widgets comes later.

---

## 7. What AGL deliberately leaves out

| Omitted | Why |
|---|---|
| Methods, classes, inheritance | Dispatch makes "what does this call do?" depend on runtime type and remote code. Functions plus ADTs keep every call statically resolvable. |
| Traits / type classes (v0) | Instance resolution is non-local reasoning. v1 plans *explicit* interfaces whose implementations must live next to the type or the interface (coherence), never orphaned. |
| Macros | They change syntax and semantics locally in ways an agent cannot see from the call site. |
| Exceptions, null | Failure paths that do not appear in types. Use `Result` and `Option`. |
| Implicit conversions, operator overloading | Values change meaning silently. |
| Shadowing, default arguments | The same name or the same call means different things in different places. |
| Global mutable state | It breaks local reasoning and parallel builds and tests. |
| Significant indentation | It is the main source of mechanical edit failures [9]. |
| Tuples | Positional meaning is lost when code is refactored; named records survive. |

---

## 8. Risks and open questions

1. **Cold start (§1.7).** A new language starts with no training data. The
   mitigations are listed above. The honest expectation is that AGL needs
   synthetic-data fine-tuning to match mainstream languages on raw generation
   quality. Its advantage should show in *maintenance* tasks, with fewer silent
   errors and faster repair.
2. **Verbosity.** Labels and explicit signatures cost tokens. This needs measuring:
   tokens per *successful* task, not per line.
3. **Constrained decoding.** The grammar is small and LL-style, so it can drive
   grammar-constrained decoding. Type-constrained decoding should be optional given
   the alignment results in [2].
4. **Expressiveness.** Without traits, some generic code passes comparison
   functions explicitly (see `examples/tree`). Interfaces are planned for v1.
5. **Static verification.** Runtime contracts are cheap and always available;
   full SMT verification is harder. The plan is to discharge contracts statically
   where possible and fall back to runtime checks.

---

## 9. How to validate the design (evaluation plan)

- **Generation:** translate MultiPL-E / HumanEval [20] to AGL and compare pass@1
  with the language card in context against Python, TypeScript and Rust. Measure
  compile-fix iterations and tokens.
- **Maintenance (the real target):** generate a large synthetic AGL monorepo plus
  SWE-style tasks (rename an API, add an enum variant, change an effect, fix a bug
  from a failing contract). Measure success rate, silent-regression rate, edit
  failures and context tokens, with and without `agl context`.
- **Ablations:** argument labels on/off, method syntax allowed, shadowing allowed,
  effects off, fixes off. Each rule must justify itself with data.

---

## 10. Roadmap

| Phase | Deliverables |
|---|---|
| **0 (this repo)** | Spec, language card, reference checker + interpreter, test runner, `sig`/`context`/`explain`, JSON diagnostics with fixes |
| 1 | `agl fmt` (canonical printer), index/LSP server, structural edit API, package manifests, interface hashing and incremental cache, `agl fix` (apply all fixes) |
| 2 | Typed IR, C11 backend with Perceus RC, FFI, iOS/Android/Windows build templates |
| 3 | Interfaces (coherent traits), `async` and structured concurrency, static contract verification (SMT), `@deprecated` migrations, package effect budgets |
| 4 | LLVM and WASM backends, UI library, synthetic training corpus and fine-tuning, public benchmarks |

---

## References

1. Mündler et al., *Type-Constrained Code Generation with Language Models* (PLDI 2025). [arXiv:2504.09246](https://arxiv.org/abs/2504.09246)
2. *The Alignment Problem in Constrained Code Generation*. [arXiv:2606.21619](https://arxiv.org/pdf/2606.21619)
3. Zhang et al., *LLM Hallucinations in Practical Code Generation: Phenomena, Mechanism, and Mitigation*. [arXiv:2409.20550](https://arxiv.org/abs/2409.20550)
4. *On the Impacts of Contexts on Repository-Level Code Generation* (RepoExec). [arXiv:2406.11927](https://arxiv.org/html/2406.11927v4)
5. *aiXcoder-7B-v2: Training LLMs to Fully Utilize the Long Context in Repository-level Code Completion*. [arXiv:2503.15301](https://arxiv.org/pdf/2503.15301)
6. *SemanticForge: Repository-Level Code Generation through Semantic Knowledge Graphs and Constraint Satisfaction*. [arXiv:2511.07584](https://arxiv.org/html/2511.07584v1)
7. *Sense and Sensitivity: Examining the Influence of Semantic Recall on Long Context Code Reasoning*. [arXiv:2505.13353](https://arxiv.org/abs/2505.13353)
8. Liu et al., *Lost in the Middle: How Language Models Use Long Contexts*. [arXiv:2307.03172](https://arxiv.org/abs/2307.03172)
9. Aider documentation: [edit formats](https://aider.chat/docs/more/edit-formats.html), [edit errors](https://aider.chat/docs/troubleshooting/edit-errors.html), [unified diffs](https://aider.chat/docs/unified-diffs.html)
10. Deligiannis et al., *Fixing Rust Compilation Errors using LLMs* (RustAssistant). [arXiv:2308.05177](https://arxiv.org/abs/2308.05177)
11. *SmartC2Rust: Iterative, Feedback-Driven C-to-Rust Translation via Large Language Models*. [arXiv:2409.10506](https://arxiv.org/pdf/2409.10506)
12. *Compiler-Guided Inference-Time Adaptation: Improving GPT-5 Programming Performance in Idris*. [arXiv:2602.11481](https://arxiv.org/html/2602.11481)
13. Study of LLM-generated Dafny annotations using the verifier and test assertions as oracles (Jan 2026). [arXiv:2601.12845](https://arxiv.org/html/2601.12845)
14. *A benchmark for vericoding: formally verified program synthesis*. [arXiv:2509.22908](https://arxiv.org/html/2509.22908v1)
15. Cassano et al., *Knowledge Transfer from High-Resource to Low-Resource Programming Languages for Code LLMs* (MultiPL-T, OOPSLA 2024). [arXiv:2308.09895](https://arxiv.org/pdf/2308.09895v4)
16. *Enhancing Code Generation for Low-Resource Languages: No Silver Bullet*. [arXiv:2501.19085](https://arxiv.org/html/2501.19085v1)
17. *No Resource, No Benchmarks, No Problem? Evaluating and Improving LLMs for Code Generation in No-Resource Languages*. [arXiv:2606.16827](https://arxiv.org/pdf/2606.16827)
18. Moumoula et al., *Programming Language Confusion: When Code LLMs Can't Keep their Languages Straight*. [arXiv:2503.13620](https://arxiv.org/abs/2503.13620)
19. *LangChoiceBench* [arXiv:2608.06041](https://arxiv.org/pdf/2608.06041); *A Study of LLMs' Preferences for Libraries and Programming Languages* [arXiv:2503.17181](https://arxiv.org/abs/2503.17181)
20. Cassano et al., *MultiPL-E: A Scalable and Extensible Approach to Benchmarking Neural Code Generation*. [arXiv:2208.08227](https://arxiv.org/abs/2208.08227)
21. MoonBit team, [*The future of programming languages in the era of LLM*](https://www.moonbitlang.com/blog/ai-coding); Fei et al., LLM4Code 2024 ([pdf](https://llm4code.github.io/assets/pdf/papers/7.pdf))
22. Leijen, *Koka: Programming with Row Polymorphic Effect Types*. [arXiv:1406.2061](https://arxiv.org/abs/1406.2061); [Koka project](https://www.microsoft.com/en-us/research/project/koka/)
23. Unison, [*The big idea*](https://unison-lang.org/docs/the-big-idea)
24. Dagan et al., *Getting the most out of your tokenizer for pre-training and domain adaptation*. [arXiv:2402.01035](https://arxiv.org/html/2402.01035v2)
25. Nim [backend integration](https://nim-lang.org/docs/backends.html); V [compiling for iOS](https://docs.vlang.io/compiling-for-ios.html)

Further reading: *Position Paper: Programming Language Techniques for Bridging LLM Code Generation Semantic Gaps* ([arXiv:2507.09135](https://arxiv.org/abs/2507.09135)); *Renaissance of Literate Programming in the Era of LLMs* ([arXiv:2502.17441](https://arxiv.org/abs/2502.17441)); *Quasar: A Programming Language Specialized for LLM Code Actions* ([arXiv:2506.12202](https://arxiv.org/pdf/2506.12202)); *Pel* ([arXiv:2505.13453](https://arxiv.org/pdf/2505.13453)).
