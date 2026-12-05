# AGL language card (v0.1)

This compact reference is meant to fit in a model's prompt. AGL is statically typed,
expression-oriented, immutable by default, and has no null, exceptions, methods,
inheritance, macros, implicit conversions, shadowing or global mutable state.

## Files and modules
```
/// Module doc.
module billing.invoice            // must live in billing/invoice.agl
use std.io                        // module import: call as io.print(...)
use billing.tax.{Rate, apply}     // item import: call as apply(...)
```
- `use` lines come first. Imports form a DAG (no cycles).
- The pure core modules `list`, `str`, `int`, `float` and `map` are always in scope: call
  `list.len(xs)` with no `use`. Modules with effects (`io`, `fs`, `net`, `time`, `rand`, `env`)
  and `debug` must be imported. These module names cannot be used for locals.
- Items are private unless marked `pub`.

## Types
- Built-in: `Int` (64-bit, overflow panics), `Float`, `Bool`, `Str`, `Unit`, `Never`,
  `List[T]`, `Map[K, V]` (K is Int or Str), `Option[T]` (`Some(x)`/`None`),
  `Result[T, E]` (`Ok(x)`/`Err(e)`), function types `fn(Int, Str) -> Bool with io`.
- Records and enums (sum types). Generics use `[T]`.
```
/// A 2D point.
pub type Point = {
  x: Float
  y: Float
}

pub enum Shape {
  Circle(center: Point, radius: Float)
  Rect(min: Point, max: Point)
  Empty
}

enum Tree[T] {
  Leaf
  Node(left: Tree[T], value: T, right: Tree[T])
}
```

## Functions, effects, contracts
```
/// Docs use `///` and attach to the next item.
pub fn area(shape: Shape) -> Float
  ensures result >= 0.0              // checked postcondition (`result` = return value)
{
  match shape {
    Shape.Circle(_, r) => 3.14159 * r * r
    Shape.Rect(lo, hi) => (hi.x - lo.x) * (hi.y - lo.y)
    Shape.Empty => 0.0
  }
}

fn safe_div(a: Int, b: Int) -> Result[Int, Str]
  requires a >= 0                    // checked precondition
{
  if b == 0 { return Err("division by zero") }
  Ok(a / b)
}

fn main() -> Unit with io {          // effects: io fs net time rand env async ffi
  io.print("area = {area(Shape.Empty)}")
}
```
- Parameter and return types are always written. Inside bodies, `let` types are inferred.
- A function must declare (`with a + b`) every effect of everything it calls. Pure is the default.
- The last expression of a block is its value. `return` exits early.
- Contracts must be pure. A failed `requires` blames the caller; a failed `ensures` blames the function.

## Calls: first argument positional, the rest labelled
```
area(s)                                   // one argument
rect(origin, max: corner)                 // label = parameter name, in order
list.push(xs, item: 4)
Shape.Circle(center: p, radius: 2.0)      // variants are called like functions
let f = fn(x: Int) -> Int { x * 2 }       // lambda: typed params and return
f(3)                                      // lambdas and function values: positional only
```
This applies to your own functions too: `fn clamp(x: Int, lo: Int, hi: Int)` is called
`clamp(v, lo: 0, hi: 9)`. There are no methods. Write `list.len(xs)`, not `xs.len()`.

## Statements and expressions
```
let total = 0                  // immutable binding
var count = 0                  // mutable local
var out: List[Int] = []        // an empty collection needs its type written
count = count + 1
let p2 = p with { x: 1.0 }     // copy of record p with x changed
if a > b { a } else { b }      // if is an expression
while i < n { i = i + 1 }
for x in xs { ... }            // xs: List[T]
for i in 0..n { ... }          // half-open range
match opt {
  Some(v) if v > 0 => v        // guard
  Some(_) => 0
  None => -1
}
let v = parse(text)?           // unwrap Ok/Some, or return the Err/None early
assert list.len(xs) == 3       // in tests and bodies; failure reports both sides
"x = {x}, total = {a + b}"     // interpolation; \{ for a literal brace
```
Operators: `+ - * / %` (Int or Float, never mixed), `+` also joins Str, `== != < <= > >=`,
`and or not`; `true`, `false`. Comparisons do not chain.
Statements end at a newline (or `;`). Indentation is not significant.

## Tests
```
test "safe_div rejects zero" {
  assert safe_div(1, b: 0) == Err("division by zero")
}
```

## Rules the checker enforces
- Naming: `snake_case` values, functions, fields and modules; `UpperCamelCase` types and variants.
- No shadowing. A local may not reuse a name from an enclosing scope or the module.
- `match` must be exhaustive. List each variant rather than using `_` where you can.
- Values are immutable. `list.push`, `map.set` and `with` return new values.
- An unused non-Unit value is an error. Discard it explicitly with `let _ = expr`.
- Numbers never convert implicitly: `int.to_float(n)`, `float.to_int(x)`, `int.to_str(n)`.

## Standard library (print any module with `agl sig std.NAME`)
- `io`: `print`, `eprint`, `read_line`.
- Ranges are `start`/`end`, half-open: `str.slice(s, start: 1, end: 3)`, `list.range(0, end: n)`.
- `list`: `len`, `is_empty`, `push`, `get`, `set`, `first`, `last`, `concat`, `reverse`, `slice`, `contains`, `map`, `filter`, `fold`, `any`, `all`, `find`, `sort`, `sort_by`, `range`, `sum`.
- `str`: `len`, `is_empty`, `split`, `join`, `contains`, `starts_with`, `ends_with`, `index_of`, `slice`, `trim`, `to_upper`, `to_lower`, `chars`, `replace`, `repeat`, `char_code`, `from_char_code`, `is_digit`, `is_alpha`, `is_upper`, `is_lower`.
- `int`: `to_str`, `parse`, `to_float`, `abs`, `min`, `max`, `pow`, `div_floor`, `mod_floor` (floor semantics like Python `//` and `%`; `/` and `%` truncate).
- `float`: `to_str`, `parse`, `to_int`, `sqrt`, `abs`, `floor`, `ceil`, `round`, `pow`, `min`, `max`.
- `map`: `new`, `set`, `get`, `has`, `remove`, `keys`, `values`, `len`.
- Others: `fs` (`read`, `write`), `time` (`now_ms`), `rand` (`int`), `env` (`args`), `debug` (`panic`).

## Toolchain (use `--json` for machine-readable output)
`agl check F` · `agl run F` · `agl test F` · `agl sig F|std.M` · `agl context F name` · `agl explain CODE`
Each diagnostic has a stable code, an exact location and, when the intent is clear, a `fix` you can apply directly
(`agl fix F` applies them all). Edit by name, not by line: `agl edit replace|add|delete F name --with SRC`,
`agl rename F name new_name` (updates every reference). Query: `agl users F name`, `agl effects F fn`.
All of this is also an MCP server: `agl mcp`.
