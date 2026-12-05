# AGL

**A programming language designed for LLMs to write and maintain very large
codebases** (hundreds of millions of lines), targeting Windows, Linux, macOS,
iOS and Android.

AGL is built on one idea: *every fact an agent needs in order to make a correct
edit should be stated locally, checkable by the compiler, and retrievable by name.*
Signatures state types, effects and contracts. Every name resolves to exactly one
definition, at a path derived from its name. Every error has a stable code, a JSON
form and, usually, a fix that can be applied mechanically.

```
module inventory.stock

use std.map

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

## Documents

| | |
|---|---|
| [docs/DESIGN.md](docs/DESIGN.md) | Research basis, principles, scaling and cross-platform architecture, risks, roadmap |
| [docs/SPEC.md](docs/SPEC.md) | Language specification |
| [docs/LANGUAGE_CARD.md](docs/LANGUAGE_CARD.md) | ~1,500-token reference to put in an LLM's prompt (`agl card`) |
| [docs/MCP.md](docs/MCP.md) | Using AGL from coding agents (Claude Code and others) through the MCP server |

## Quick start

```bash
cargo build --release
```

```bash
./target/release/agl run examples/inventory/main.agl
```

```bash
./target/release/agl test examples/shapes/main.agl
```

```bash
./target/release/agl check tests/errors/method_call.agl --json
```

```bash
./target/release/agl context examples/inventory/main.agl take
```

## The toolchain (`agl`)

| Command | What it gives an agent |
|---|---|
| `check F [--json]` | Type, effect and style errors with stable codes and machine-applicable fixes |
| `run F [-- args]` | Runs `main`; runtime failures are structured and blame caller or callee |
| `test F [--json]` | Runs every `test` block; failed asserts show both operands |
| `sig F` / `sig std.list` | The interface layer only: docs, signatures, effects, contracts, types |
| `context F name` | A minimal context pack: a definition, its dependencies' signatures, and its users |
| `explain E0401` | What a diagnostic means and how to fix it |
| `card` | The language card |
| `users F name [--json]` | Every reference to a definition (or one variant): calls, qualified uses, types, patterns, `use` lists |
| `effects F fn [--json]` | The effects a function declares and the transitive set its callees declare: proof that it is pure |
| `edit replace\|add\|delete F ...` | Structural edits by definition name; text outside the edit is kept byte for byte; re-checks; `--atomic` |
| `rename F name new_name` | Renames a function, type, enum or variant and every reference across modules |
| `fix F [--dry-run]` | Applies every machine-applicable fix, re-checks, repeats until none remain |
| `hash F [--json]` | A hash of each module interface and each definition (groundwork for incremental re-checking) |
| `mcp [--root DIR]` | Model Context Protocol server exposing all of the above to coding agents ([docs/MCP.md](docs/MCP.md)) |

Examples of what the checker catches, each with a fix:

```
error[E0344]: AGL has no methods: `xs.len(...)` is written `list.len(xs, ...)`
  = fix: call the standard library function: replace `xs.len()` with `list.len(xs)`

error[E0401]: `io.print` requires the `io` effect, which the enclosing function does not declare
  = fix: add `io` to the enclosing signature: insert ` with io`

error[E0202]: unknown type `String`
  = fix: AGL spells this type `Str`: replace `String` with `Str`

error[E0304]: argument 2 of `area` must be labelled `height:`
  = fix: add the label: insert `height: `
```

## Repository layout

```
src/         reference toolchain in Rust (no dependencies)
  lexer.rs parser.rs ast.rs    syntax
  loader.rs                    module path ↔ file path, import DAG
  checker.rs                   resolution, types, effects, labels, exhaustiveness, style
  interp.rs                    reference interpreter (defines the semantics)
  std_lib.rs                   standard library catalog (signatures written in AGL)
  tools.rs errors.rs diag.rs   sig/context views, error catalog, diagnostics
docs/        design, specification, language card
examples/    runnable programs with expected output
tests/       end-to-end tests: examples, 20+ error cases, runtime contract failures
```

## Status

This is version 0.1: the language design and a working reference implementation
(type, effect and contract checker plus interpreter). The interpreter runs anywhere
Rust runs. Agents get structural edits by name, reference and effect queries,
`agl fix` and an MCP server. The native C/LLVM/WASM backends, formatter, persistent
index/LSP server, incremental checking and static contract verification are on the
[roadmap](docs/DESIGN.md#10-roadmap).
