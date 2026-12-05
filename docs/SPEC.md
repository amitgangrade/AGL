# AGL language specification (v0.1)

This document defines AGL as implemented by the reference toolchain in this
repository. Where the prototype and this text disagree, it is a bug in one of them.
For the reasons behind each rule see [DESIGN.md](DESIGN.md); for a prompt-sized
summary see [LANGUAGE_CARD.md](LANGUAGE_CARD.md).

## 1. Lexical structure

- **Encoding.** Source files are UTF-8. Non-ASCII characters may appear only in
  string literals and comments.
- **Comments.** `// text` runs to the end of the line. `/// text` is a *doc comment*.
  It attaches to the item, field or variant that follows it, and to the module when
  it precedes `module`. `//// text` (four or more slashes) is an ordinary comment.
- **Identifiers.** `[A-Za-z_][A-Za-z0-9_]*`. `_` alone is the wildcard.
- **Keywords.** `module use pub fn type enum let var if else match for in while
  break continue return true false test assert requires ensures with and or not`.
- **Integer literals.** Decimal digits with optional `_` separators. The value must
  fit in a signed 64-bit integer. A leading `-` is the negation operator, folded
  into the literal.
- **Float literals.** `digits.digits`, with both sides required (`1.0`, `0.5`).
- **String literals.** `"..."`. Escapes: `\n \t \r \0 \\ \" \{ \}`. `{expr}`
  interpolates any non-function expression using its display form (§12.5). A string
  may span lines.
- **Operators and punctuation.** `( ) [ ] { } , : ; . .. -> => ? + - * / % == != < <= > >= =`.
  `&&`, `||` and `!` are rejected with a fix to `and`, `or` and `not` (E0101).
- **Statement termination.** A newline ends a statement when the previous token can
  end an expression (an identifier, a literal, `)`, `]`, `}`, `?`, `true`, `false`,
  `break`, `continue` or `return`) **and** the newline is not inside `(...)` or `[...]`.
  `;` also ends a statement. Indentation is never significant.

## 2. Programs, modules and files

- Every file is one module and starts with `module a.b.c` (an optional doc comment
  may come first). A module whose path is `a.b.c` lives at `ROOT/a/b/c.agl` (E0213).
  ROOT is derived from the entry file and its module path.
- `use` declarations come before every item (E0112):
  - `use a.b` imports module `a.b`; its public items are reached as `b.name`.
  - `use a.b.{x, Y}` imports the named public items directly.
  - `use std.NAME` imports a standard library module (`io`, `list`, `str`, `int`,
    `float`, `map`, `fs`, `time`, `rand`, `env`, `debug`).
  - The prelude: the pure core modules `list`, `str`, `int`, `float` and `map` are
    in scope in every module without `use` (importing them is allowed but
    redundant). Modules with effects (`io`, `fs`, `net`, `time`, `rand`, `env`)
    and `debug` must be imported, so a module's `use` lines list its
    capabilities. A module-level item with a prelude name takes precedence; a
    local may not reuse one (E0502).
- The import graph between user modules must be acyclic (E0210).
- Items are private to their module unless declared `pub` (E0208).
- One name is bound once per module, whether it is an item, an imported item or a
  module alias (E0203).

## 3. Items

```
Item     = Doc* ( FnDecl | RecordDecl | EnumDecl | TestDecl )
FnDecl   = "pub"? "fn" Ident Generics? "(" Params? ")" ( "->" Type )? Effects?
           ( "requires" Expr | "ensures" Expr )* Block
Generics = "[" Ident ( "," Ident )* "]"
Params   = Ident ":" Type ( "," Ident ":" Type )* ","?
Effects  = "with" Ident ( "+" Ident )*
RecordDecl = "pub"? "type" Ident Generics? "=" "{" Fields "}"
EnumDecl   = "pub"? "enum" Ident Generics? "{" ( Ident ( "(" Fields ")" )? Sep )* "}"
Fields     = ( Doc* Ident ":" Type Sep )*          // Sep = "," or newline
TestDecl   = "test" StringLiteral Block
```

- A function without `->` returns `Unit`. Every parameter has a type (E0115).
- `requires` clauses are evaluated, with the parameters bound, before the body runs.
  `ensures` clauses are evaluated after it, with `result` bound to the return value.
  Both must have type `Bool` and must be pure (E0403).
- `type` declares a **record** (a nominal product type with named fields).
  `enum` declares a **sum type**. A variant's fields are named.
- `test` blocks are type-checked with every effect allowed and run by `agl test`.

## 4. Types

| Type | Values |
|---|---|
| `Int` | 64-bit signed integers; overflow panics (R0101) |
| `Float` | IEEE-754 double |
| `Bool` | `true`, `false` |
| `Str` | immutable Unicode strings; length counts characters |
| `Unit` | `()` |
| `Never` | no values (`return`, `break`, `continue`, `debug.panic`) |
| `List[T]` | immutable sequences |
| `Map[K, V]` | immutable ordered maps; K must be `Int` or `Str` |
| `Option[T]` | `None`, `Some(value)` |
| `Result[T, E]` | `Ok(value)`, `Err(error)` |
| `fn(A, B) -> R with e1 + e2` | functions and lambdas |
| `Name`, `Name[T, ...]`, `module.Name` | user records and enums |

- **Typing is nominal** for records and enums, and structural for built-in
  constructors and function types.
- **No subtyping**, except one case: where a function type is expected, a function
  whose effect set is a *subset* of the expected one is accepted.
- **Generics.** Generic functions and types are instantiated implicitly at each use.
  Type parameters are opaque inside generic bodies: no operators apply to them
  except `==` and `!=`.
- **Inference.** Signatures are explicit. Inside a body, `let` bindings, list
  literals, `None`, `map.new()` and so on are inferred by unification. When a type is
  still unknown where it must be known (field access, indexing, `?`), the compiler
  reports E0350 and asks for an annotation.
- `Never` unifies with every type.

## 5. Names and scopes

A name is resolved by looking, in order, at:
1. local bindings (parameters, `let`/`var`, pattern bindings, `for` variables,
   `result` in `ensures`);
2. module bindings (items of the module, imported items, module aliases);
3. the prelude: `None`, `Some`, `Ok`, `Err`.

A dotted path `a.b.c` resolves as follows. If `a` is a local, it is field access
`a.b`, then `.c`. If `a` is an enum, `a.b` is a variant. If `a` is a module alias,
`b` is an item of that module, and `c` may then be a variant of `b`.

**Rules:**
- **No shadowing.** A local may not reuse the name of any visible local, or of any
  module binding (E0502).
- **Naming.** `snake_case` for functions, parameters, locals and fields;
  `UpperCamelCase` for types, enums, variants and type parameters (E0501). Each
  violation comes with a renaming fix.

## 6. Expressions

Precedence, from lowest to highest:

| Level | Operators | Associativity |
|---|---|---|
| 1 | `or` | left |
| 2 | `and` | left |
| 3 | `== != < <= > >=` | none (chaining is E0114) |
| 4 | `+ -` | left |
| 5 | `* / %` | left |
| 6 | unary `-`, `not` | prefix |
| 7 | call `f(...)`, field `.x`, index `[i]`, `?`, `with { ... }` | postfix |

Primary expressions:
- literals; `()`; `[a, b, c]` (list); paths; `( e )`.
- `Name { field: e, ... }`: a record literal. Every field must be given exactly
  once (E0340, E0341). The parser treats `UpperName {` as a record literal only when
  it is followed by `ident :`.
- `e with { field: v, ... }`: a copy of record `e` with the listed fields replaced.
- `if c { ... } else { ... }`: an expression. Without `else` it has type `Unit` (E0316).
- `match e { Pattern (if Guard)? => Expr, ... }`.
- `{ stmts; tail }`: a block. Its value is the final expression statement, or `Unit`.
- `fn(x: T, ...) -> R (with effs)? { ... }`: a lambda. It captures the visible
  locals **by value**, and assigning to a captured variable is E0332.
- `return e?`, `break`, `continue`: type `Never`.
- `assert e`: type `Unit`; `e` must be `Bool`.
- `e?`: on `Result[T, E]` it yields `T` or returns `Err(e)` from the enclosing
  function or lambda, whose return type must be `Result[_, E]`. On `Option[T]` it
  yields `T` or returns `None` (E0361).

Operators:
- `+ - * / %` require both operands to have the same type, `Int` or `Float`. `+`
  also concatenates `Str`. There are **no implicit conversions** (E0312).
- Comparisons `< <= > >=` apply to `Int`, `Float` and `Str`. `==` and `!=` apply to
  any non-function type and compare structurally.
- `and`, `or` and `not` take `Bool` and short-circuit.
- Integer `/` truncates toward zero. Integer `/` and `%` by zero panic (R0102).

Evaluation order is strictly left to right: the callee before its arguments,
arguments in order, and the left operand before the right.

## 7. Calls and argument labels

A call `f(a1, l2: a2, ..., ln: an)` must give exactly as many arguments as there
are parameters (E0303). When `f` is a **named** function, std function or variant
constructor:
- the first argument may be unlabelled;
- every other argument must be labelled with its parameter name (E0304), in
  declaration order (E0305).

Calls to function *values* (lambdas, parameters of function type) are positional
only (E0306). AGL has no methods. A call that looks like a method on a built-in
type (`xs.len()`) is rejected with a fix to the std form (E0344).

## 8. Statements

```
Stmt = "let" Ident (":" Type)? "=" Expr          // immutable binding
     | "var" Ident (":" Type)? "=" Expr          // mutable binding
     | Ident "=" Expr                            // assignment to a local `var`
     | "while" Expr Block
     | "for" Ident "in" Expr ( ".." Expr )? Block  // List[T] or Int range [a, b)
     | Expr
```
- Only local `var`s can be assigned (E0331, E0333). Records and collections are
  immutable values.
- An expression statement must have type `Unit` or `Never`; a discarded value is
  E0370. Write `let _ = e` to discard deliberately.
- Loop bodies must have type `Unit`.

## 9. Patterns and `match`

```
Pattern = "_" | lowercase_ident | IntLit | "-" IntLit | StrLit | "true" | "false"
        | Path ( "(" Pattern ("," Pattern)* ")" )?
```
- A lowercase identifier **binds**. A capitalized or dotted path names a **variant**
  (E0322). Built-in variants are written bare (`Some(x)`, `None`, `Ok(v)`, `Err(e)`);
  user variants are qualified (`Shape.Circle(c, r)`).
- Variant patterns list every field positionally (E0323).
- **Exhaustiveness (E0320).** A match is exhaustive when it has an unguarded
  wildcard or binding arm, or when every variant of the scrutinee's enum (or both
  `true` and `false`) is covered by an unguarded arm whose sub-patterns are all
  wildcards or bindings. Matches on `Int` and `Str` need a catch-all arm.

## 10. Effects

The effects are `io`, `fs`, `net`, `time`, `rand`, `env`, `async` and `ffi` (E0402
for anything else).

- A function's effects are exactly those it declares with `with`. Functions without
  `with` are **pure**.
- A call requires the callee's declared effects to be a subset of the caller's
  (E0401, with a fix that adds them to the signature).
- A lambda declares its own effects. Calling a function *value* requires the effects
  in its type.
- Standard library callbacks (`list.map`, `list.fold`, ...) accept functions with
  **any** effects. Passing an effectful callback to such a parameter requires those
  effects at the call site.
- Contracts are checked with no effects allowed (E0403). Tests allow all effects.

## 11. Contracts and tests

- `requires P`: if `P` is false when the function is entered, the program panics
  with R0201. The location is the **call site**, and the report includes the
  argument values.
- `ensures Q`: if `Q` (with `result` bound) is false when the function returns, the
  program panics with R0202. The location is the **clause**, and the report includes
  the arguments and the result.
- `assert P` panics with R0204. If `P` is a comparison, both operand values are
  reported.
- `agl test` runs every `test` block of every loaded module, isolated from the
  others, and reports each result.

## 12. Runtime semantics

1. **Values** are immutable. Records, lists and maps are shared structurally, and
   "updates" create new values.
2. **Integer arithmetic** is checked; overflow panics (R0101). Float arithmetic
   follows IEEE-754.
3. **Equality** is structural and deep. Function values cannot be compared (a
   compile-time error).
4. **Panics** are unrecoverable. Each has a stable code (R01xx runtime, R02xx
   contracts), a location, notes and a stack trace. Expected failures use `Result`.
5. **Display form**, used by interpolation: `Int` in decimal; `Float` shortest
   round-trip with at least one decimal place (`2.0`); `Str` raw at top level and
   quoted inside collections; `[1, 2]`; `{"k": 1}`; `Point { x: 1.0, y: 2.0 }`;
   `Shape.Circle(center: ..., radius: 1.0)`; `Some(1)`, `None`, `Ok(1)`, `Err("e")`.
6. **Recursion depth** is limited (R0105) so that runaway recursion becomes a
   diagnosable error rather than a crash.

## 13. Standard library

The catalog is `src/std_lib.rs`, where signatures are written in AGL. Run
`agl sig std.NAME` to print a module with documentation. Every collection function
returns a new value.

Text and number helpers beyond the basics:
- `str.char_code(c: Str) -> Int` and `str.from_char_code(code: Int) -> Str` convert between
  a character and its Unicode code point (both panic with R0107 on bad input).
- `str.is_digit`, `str.is_alpha`, `str.is_upper`, `str.is_lower` test a whole string:
  digits are ASCII `0-9`; `is_upper`/`is_lower` need at least one letter and no letter of
  the opposite case; all are false for the empty string.
- `int.div_floor(a, by: b)` and `int.mod_floor(a, by: b)` round toward negative infinity
  (Python `//` and `%`), unlike the operators `/` and `%`, which truncate toward zero. A zero
  divisor panics (R0102).

## 14. Tooling contract

| Command | Purpose |
|---|---|
| `agl check F [--json]` | Parse, resolve and type-check F and its imports |
| `agl run F [--json] [-- args]` | Check, then run `fn main()` of the entry module |
| `agl test F [--json]` | Run every `test` in the loaded program |
| `agl sig F \| std.M [--all]` | Interface view: docs, signatures, contracts, types; no bodies |
| `agl context F name` | Context pack: definition + dependency signatures + users |
| `agl explain CODE` | Long explanation of a diagnostic code |
| `agl card` | Print the language card |
| `agl users F NAME [--json]` | Every reference to a definition, with file:line:col and the enclosing definition |
| `agl effects F NAME [--json]` | Effects a function declares, and the transitive set its callees declare |
| `agl edit replace F NAME --with SRC` | Replace a definition, including its `///` docs |
| `agl edit add F --with SRC [--after NAME] [--module a.b]` | Add definitions after NAME, or at the end of a module |
| `agl edit delete F NAME` | Delete a definition and its docs |
| `agl rename F NAME NEW_NAME` | Rename a function, type, enum or variant and every reference |
| `agl fix F [--dry-run] [--json]` | Apply every machine-applicable fix; re-check; repeat (at most 10 rounds) |
| `agl hash F [--json]` | FNV-1a hashes of each module interface (`agl sig` text, normalized) and each definition |
| `agl mcp [--root DIR]` | Model Context Protocol server on stdio (see `docs/MCP.md`) |

JSON mode prints one object per line. Diagnostics look like this:
```json
{"kind":"diagnostic","code":"E0401","severity":"error","message":"...",
 "location":{"file":"a.agl","line":5,"col":3,"end_line":5,"end_col":11,"start_offset":71,"end_offset":79},
 "notes":["..."],
 "fix":{"description":"add `io` to the enclosing signature",
        "location":{...},"replacement":" with io"}}
```
A `fix` replaces the bytes `[start_offset, end_offset)` of `location.file` with
`replacement`. When the two offsets are equal, the fix is an insertion. Runtime
failures use `"kind":"panic"`. Test results use `"kind":"test"`, and every command
ends with a `"kind":"summary"` line. Exit codes: 0 success, 1 compile errors,
2 runtime failure or failing tests.

The agent commands (`users`, `effects`, `edit`, `rename`, `fix`, `hash`) print one
JSON object with `--json`, whose `"kind"` names the command. NAME is `name` (a
definition of the entry module, or one it imports by name), `a.b.name`, or
`Enum.Variant` / `a.b.Enum.Variant` where a variant makes sense (`users`, `rename`).
SRC is a file, or `-` for standard input.

Structural edits follow one protocol. The new source is parsed first and refused
unless it is exactly the expected definition(s): one definition with the same name
for `replace`, one or more definitions with fresh names for `add`, and never a
`module` or `use` line. `rename` refuses a name that breaks the naming rules, is a
keyword or built-in type, or collides with a definition or import in the defining
module or in any module that imports the item by name; it updates the references
in the program loaded from F (the entry and its imports). Only the edited byte ranges
change (an item's range includes its `///` docs); all other bytes, comments
included, are preserved. The whole program is then re-checked and the report lists
its diagnostics:
```json
{"kind":"edit","op":"rename","target":"geometry.shapes.area","applied":true,
 "rolled_back":false,"files":["..."],"new_name":"surface","sites":6,
 "errors":0,"introduced":0,"diagnostics":[]}
```
`introduced` counts diagnostics that were not present before the edit. With
`--atomic`, an edit that introduces any is not written (`"rolled_back":true`).
Without it the edit is written even if the program no longer checks, so multi-step
refactors can pass through broken states. Edit exit codes: 0 applied and the
program checks, 1 applied with errors, 3 refused or rolled back (no file changed).

`agl fix` applies the fixes of all diagnostics from the end of each file backwards,
skipping a fix that overlaps one already chosen (it is retried in the next round),
re-checks, and repeats until no fixable diagnostic remains or 10 rounds have run.

`agl effects` follows every function a function calls or uses as a value, across
modules, plus the standard library functions they use; `"pure":true` means that
neither the function nor anything it reaches declares an effect.
