//! The built-in standard library catalog. Signatures are written in AGL
//! syntax and parsed by the real parser, so `agl sig std.list` prints them
//! verbatim. The effect `any` (only allowed here) marks callback parameters
//! that may have any effects; the caller then needs those effects itself.

pub struct BuiltinDef {
    pub module: &'static str,
    pub name: &'static str,
    pub sig: &'static str,
    pub doc: &'static str,
}

/// The closed set of effect names. Unknown effects are compile errors.
pub const KNOWN_EFFECTS: &[(&str, &str)] = &[
    ("io", "console input/output"),
    ("fs", "file system access"),
    ("net", "network access"),
    ("time", "reading clocks"),
    ("rand", "randomness"),
    ("env", "process environment and arguments"),
    ("async", "suspension / concurrency"),
    ("ffi", "calls into foreign (C, Swift, Kotlin) code"),
];

macro_rules! b {
    ($m:expr, $n:expr, $s:expr, $d:expr) => {
        BuiltinDef { module: $m, name: $n, sig: $s, doc: $d }
    };
}

pub static BUILTINS: &[BuiltinDef] = &[
    // io
    b!("io", "print", "fn print(text: Str) -> Unit with io", "Write a line to standard output."),
    b!("io", "eprint", "fn eprint(text: Str) -> Unit with io", "Write a line to standard error."),
    b!("io", "read_line", "fn read_line() -> Option[Str] with io", "Read one line from standard input (without the newline); None at end of input."),
    // list
    b!("list", "len", "fn len[T](xs: List[T]) -> Int", "Number of elements."),
    b!("list", "is_empty", "fn is_empty[T](xs: List[T]) -> Bool", "True when the list has no elements."),
    b!("list", "push", "fn push[T](xs: List[T], item: T) -> List[T]", "A new list with `item` appended."),
    b!("list", "get", "fn get[T](xs: List[T], index: Int) -> Option[T]", "Element at `index`, or None when out of bounds."),
    b!("list", "set", "fn set[T](xs: List[T], index: Int, item: T) -> List[T]", "A new list with element `index` replaced. Panics when out of bounds."),
    b!("list", "first", "fn first[T](xs: List[T]) -> Option[T]", "First element, or None."),
    b!("list", "last", "fn last[T](xs: List[T]) -> Option[T]", "Last element, or None."),
    b!("list", "concat", "fn concat[T](xs: List[T], other: List[T]) -> List[T]", "Elements of `xs` followed by elements of `other`."),
    b!("list", "reverse", "fn reverse[T](xs: List[T]) -> List[T]", "Elements in reverse order."),
    b!("list", "slice", "fn slice[T](xs: List[T], start: Int, end: Int) -> List[T]", "Elements with index in [start, end), clamped to the list bounds."),
    b!("list", "contains", "fn contains[T](xs: List[T], item: T) -> Bool", "True when some element equals `item`."),
    b!("list", "map", "fn map[T, U](xs: List[T], f: fn(T) -> U with any) -> List[U]", "Apply `f` to every element."),
    b!("list", "filter", "fn filter[T](xs: List[T], keep: fn(T) -> Bool with any) -> List[T]", "Elements for which `keep` returns true."),
    b!("list", "fold", "fn fold[T, A](xs: List[T], init: A, f: fn(A, T) -> A with any) -> A", "Combine elements left to right, starting from `init`."),
    b!("list", "any", "fn any[T](xs: List[T], pred: fn(T) -> Bool with any) -> Bool", "True when `pred` holds for some element."),
    b!("list", "all", "fn all[T](xs: List[T], pred: fn(T) -> Bool with any) -> Bool", "True when `pred` holds for every element."),
    b!("list", "find", "fn find[T](xs: List[T], pred: fn(T) -> Bool with any) -> Option[T]", "First element for which `pred` holds."),
    b!("list", "sort", "fn sort[T](xs: List[T]) -> List[T]", "Sorted ascending. Elements must be Int, Float or Str."),
    b!("list", "sort_by", "fn sort_by[T](xs: List[T], key: fn(T) -> Int with any) -> List[T]", "Stable sort ascending by an Int key."),
    b!("list", "range", "fn range(start: Int, end: Int) -> List[Int]", "The integers in [start, end)."),
    b!("list", "sum", "fn sum(xs: List[Int]) -> Int", "Sum of the elements (panics on overflow)."),
    // str
    b!("str", "len", "fn len(s: Str) -> Int", "Number of characters (Unicode scalar values)."),
    b!("str", "is_empty", "fn is_empty(s: Str) -> Bool", "True for the empty string."),
    b!("str", "split", "fn split(s: Str, sep: Str) -> List[Str]", "Split on every occurrence of `sep`."),
    b!("str", "join", "fn join(parts: List[Str], sep: Str) -> Str", "Concatenate `parts` with `sep` between them."),
    b!("str", "contains", "fn contains(s: Str, part: Str) -> Bool", "True when `part` occurs in `s`."),
    b!("str", "starts_with", "fn starts_with(s: Str, prefix: Str) -> Bool", "True when `s` begins with `prefix`."),
    b!("str", "ends_with", "fn ends_with(s: Str, suffix: Str) -> Bool", "True when `s` ends with `suffix`."),
    b!("str", "index_of", "fn index_of(s: Str, part: Str) -> Option[Int]", "Character index of the first occurrence of `part`."),
    b!("str", "slice", "fn slice(s: Str, start: Int, end: Int) -> Str", "Characters with index in [start, end), clamped."),
    b!("str", "trim", "fn trim(s: Str) -> Str", "Remove leading and trailing whitespace."),
    b!("str", "to_upper", "fn to_upper(s: Str) -> Str", "Upper-case copy."),
    b!("str", "to_lower", "fn to_lower(s: Str) -> Str", "Lower-case copy."),
    b!("str", "chars", "fn chars(s: Str) -> List[Str]", "Each character as a one-character string."),
    b!("str", "replace", "fn replace(s: Str, from: Str, to: Str) -> Str", "Replace every occurrence of `from` with `to`."),
    b!("str", "repeat", "fn repeat(s: Str, times: Int) -> Str", "`s` repeated `times` times."),
    b!("str", "char_code", "fn char_code(c: Str) -> Int", "Unicode code point of the first character of `c` (panics on the empty string)."),
    b!("str", "from_char_code", "fn from_char_code(code: Int) -> Str", "The one-character string with the given Unicode code point (panics when invalid)."),
    b!("str", "is_digit", "fn is_digit(s: Str) -> Bool", "True when `s` is non-empty and every character is an ASCII digit 0-9."),
    b!("str", "is_alpha", "fn is_alpha(s: Str) -> Bool", "True when `s` is non-empty and every character is a letter."),
    b!("str", "is_upper", "fn is_upper(s: Str) -> Bool", "True when `s` has at least one letter and no lower-case letter."),
    b!("str", "is_lower", "fn is_lower(s: Str) -> Bool", "True when `s` has at least one letter and no upper-case letter."),
    // int
    b!("int", "to_str", "fn to_str(n: Int) -> Str", "Decimal representation."),
    b!("int", "parse", "fn parse(s: Str) -> Option[Int]", "Parse a decimal integer (surrounding whitespace allowed)."),
    b!("int", "to_float", "fn to_float(n: Int) -> Float", "Convert to Float."),
    b!("int", "abs", "fn abs(n: Int) -> Int", "Absolute value."),
    b!("int", "min", "fn min(a: Int, other: Int) -> Int", "Smaller of two values."),
    b!("int", "max", "fn max(a: Int, other: Int) -> Int", "Larger of two values."),
    b!("int", "div_floor", "fn div_floor(a: Int, by: Int) -> Int", "Division rounded toward negative infinity (Python `//`). Panics when `by` is 0."),
    b!("int", "mod_floor", "fn mod_floor(a: Int, by: Int) -> Int", "Remainder with the sign of `by` (Python `%`); always `a == div_floor * by + mod_floor`. Panics when `by` is 0."),
    b!("int", "pow", "fn pow(base: Int, exp: Int) -> Int", "`base` raised to `exp` (exp >= 0; panics on overflow)."),
    // float
    b!("float", "to_str", "fn to_str(x: Float) -> Str", "Shortest round-trip representation."),
    b!("float", "parse", "fn parse(s: Str) -> Option[Float]", "Parse a decimal number."),
    b!("float", "to_int", "fn to_int(x: Float) -> Int", "Truncate toward zero (panics when out of range or NaN)."),
    b!("float", "sqrt", "fn sqrt(x: Float) -> Float", "Square root."),
    b!("float", "abs", "fn abs(x: Float) -> Float", "Absolute value."),
    b!("float", "floor", "fn floor(x: Float) -> Float", "Round down."),
    b!("float", "ceil", "fn ceil(x: Float) -> Float", "Round up."),
    b!("float", "round", "fn round(x: Float) -> Float", "Round half away from zero."),
    b!("float", "pow", "fn pow(base: Float, exp: Float) -> Float", "`base` raised to `exp`."),
    b!("float", "min", "fn min(a: Float, other: Float) -> Float", "Smaller of two values."),
    b!("float", "max", "fn max(a: Float, other: Float) -> Float", "Larger of two values."),
    // map
    b!("map", "new", "fn new[K, V]() -> Map[K, V]", "An empty map. Keys must be Int or Str."),
    b!("map", "set", "fn set[K, V](m: Map[K, V], key: K, value: V) -> Map[K, V]", "A new map with `key` bound to `value`."),
    b!("map", "get", "fn get[K, V](m: Map[K, V], key: K) -> Option[V]", "Value for `key`, or None."),
    b!("map", "has", "fn has[K, V](m: Map[K, V], key: K) -> Bool", "True when `key` is present."),
    b!("map", "remove", "fn remove[K, V](m: Map[K, V], key: K) -> Map[K, V]", "A new map without `key`."),
    b!("map", "keys", "fn keys[K, V](m: Map[K, V]) -> List[K]", "Keys in ascending order."),
    b!("map", "values", "fn values[K, V](m: Map[K, V]) -> List[V]", "Values in ascending key order."),
    b!("map", "len", "fn len[K, V](m: Map[K, V]) -> Int", "Number of entries."),
    // fs
    b!("fs", "read", "fn read(path: Str) -> Result[Str, Str] with fs", "Read a whole UTF-8 file."),
    b!("fs", "write", "fn write(path: Str, content: Str) -> Result[Unit, Str] with fs", "Create or replace a file."),
    // time, rand, env
    b!("time", "now_ms", "fn now_ms() -> Int with time", "Milliseconds since the Unix epoch."),
    b!("rand", "int", "fn int(start: Int, end: Int) -> Int with rand", "Uniform random integer in [start, end)."),
    b!("env", "args", "fn args() -> List[Str] with env", "Program arguments passed after `--`."),
    // debug
    b!("debug", "panic", "fn panic(message: Str) -> Never", "Abort with a runtime error. Use for bugs, not for expected failures (return Result)."),
];

pub fn std_modules() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = BUILTINS.iter().map(|b| b.module).collect();
    v.dedup();
    v
}

pub fn find(module: &str, name: &str) -> Option<usize> {
    BUILTINS.iter().position(|b| b.module == module && b.name == name)
}

pub fn module_static(name: &str) -> Option<&'static str> {
    BUILTINS.iter().find(|b| b.module == name).map(|b| b.module)
}
