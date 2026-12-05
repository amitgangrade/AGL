# Using AGL from coding agents (MCP)

`agl mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server. It
gives a coding agent the whole toolchain as tools: checking, running and testing,
interface and reference queries, and structural edits by definition name.

## Register it

Claude Code, from the root of an AGL project:

```bash
claude mcp add agl -- /path/to/agl mcp --root .
```

Other clients take the same command in their configuration, for example:

```json
{ "mcpServers": { "agl": { "command": "/path/to/agl", "args": ["mcp", "--root", "."] } } }
```

`--root DIR` (default: the current directory) is the project root. Every `path`
argument is relative to it, and paths that resolve outside it (through `..`, an
absolute path or a symlink) are refused. Edits never write outside it.

## Protocol

JSON-RPC 2.0 over stdio, one message per line. stdout carries only protocol
messages; logs go to stderr. The server answers `initialize` (protocol version
`2025-06-18`, capability `tools`), `ping`, `tools/list` and `tools/call`, accepts
`notifications/initialized`, and returns standard JSON-RPC errors (`-32700` parse
error, `-32600` invalid request, `-32601` unknown method, `-32602` unknown tool).
Tools run in process. A manual session:

```bash
printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"sh","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"agl_check","arguments":{"path":"examples/shapes/main.agl"}}}' \
  | ./target/release/agl mcp --root .
```

## Tools

Each result is one text item holding the JSON that the matching CLI command prints
with `--json` (JSON lines for check and test; plain text for `sig`, `context`,
`explain` and `card`).

| Tool | Arguments | What it does |
|---|---|---|
| `agl_check` | `path` | Type-check the program; diagnostics with codes, locations and fixes |
| `agl_test` | `path` | Run every `test` block; output printed by a test is in its `stdout` field |
| `agl_run` | `path`, `args?` | Run `main` with output captured: `{"status","stdout","stderr","panic"}` |
| `agl_sig` | `target`, `all?` | A module's interface (a file, or `std.list` etc.), no bodies |
| `agl_context` | `path`, `name` | A definition, the signatures it depends on, and its users |
| `agl_users` | `path`, `name` | Every reference to a definition or variant, with file:line:col |
| `agl_effects` | `path`, `name` | Declared and transitive effects of a function; `pure` |
| `agl_explain` | `code` | Explanation of a diagnostic code |
| `agl_card` | none | The language card (read it first) |
| `agl_fix` | `path`, `dry_run?` | Apply all machine-applicable fixes, re-check, repeat |
| `agl_replace_definition` | `path`, `name`, `source`, `atomic?` | Replace a definition and its docs |
| `agl_add_definition` | `path`, `source`, `after?`, `module?`, `atomic?` | Add definitions |
| `agl_delete_definition` | `path`, `name`, `atomic?` | Delete a definition and its docs |
| `agl_rename` | `path`, `name`, `new_name`, `atomic?` | Rename a definition or variant everywhere |

`path` is always the program's entry file; its imports are loaded with it. `name`
is a definition of the entry module (or one it imports by name), `a.b.name`, or
`Enum.Variant`.

`isError` is true when:
- `agl_check`, `agl_test`, `agl_run`: the program has errors, a test fails, or the
  run panics (the same cases in which the CLI exits non-zero);
- query tools: the name or file cannot be found, or the program does not check;
- `agl_fix`: the program could not be loaded or written (remaining errors are
  reported in `errors` and `remaining`, not as a tool error);
- edit tools: the edit was refused or rolled back (`"applied":false`). An applied
  edit that leaves the program with errors is not a tool error: read `errors`,
  `introduced` and `diagnostics`. Pass `atomic: true` to keep only edits that add
  no error.

## Notes

- `agl_run` and `agl_test` capture `io.print` and `io.eprint` (1 MiB per stream)
  and give the program an empty standard input. Other effects are real: `fs.write`
  writes files relative to the root. The server stops waiting after 60 seconds
  and reports a timeout; a program that never ends keeps running in its thread
  until the server exits.
- Edits check the edited program in memory before writing, so `atomic` never
  leaves a broken file behind, even briefly.
- `agl_users` and `agl_rename` see the program loaded from `path`: the entry file
  and everything it imports. Give the top-level entry (the file with `main`) so
  that every module that might refer to the definition is included. Mentions in
  comments and `///` docs are not references and are not renamed.
