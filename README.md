# navrust

Token-efficient semantic/structural navigation for AI agents in Rust
codebases, measured by retrieved chars/tool calls at zero recall loss.
Version 0.1.0.
Apache-2.0.

navrust does **not** reinvent rust-analyzer or AST parsing. It wraps:

- **racli as a pinned library dependency** (`racli = "=0.4.0"` in
  `Cargo.toml`): the daemon holds ONE persistent typed gRPC client
  (`racli::client::Client`, one channel reused across queries) talking to a
  supervised `racli server` child process (binary resolved from
  `NAVRUST_RACLI_BIN`, then `racli` on `PATH` via `which`, then the bare
  `racli` name; cwd = workspace root). Symbol-name
  resolution uses `racli::symbol::targets` (the same code path as the
  `racli` CLI's position commands, including kind/glob filtering and
  qualified-name/member handling). Hover/source formatting uses
  `racli::definition_details` (`definition_details`, `hover_text`,
  `numbered_source`). Location rendering uses
  `racli::text_position` (`display_path`, `position_text`, `SourceLines`).
- **ast-grep-outline/core/language as pinned library dependencies**
  (`ast-grep-outline = "=0.51.4"`, `ast-grep-core = "=0.51.4"`,
  `ast-grep-language = "=0.51.4"`, in-process; no ast-grep CLI required):
  `outline` parses the target file in-process with the Rust language support
  (`SupportLang::Rust`), compiles the bundled default rules once
  (`DEFAULT_OUTLINE_RULES` filtered to Rust, via `parse_outline_rules` +
  `CombinedExtractors::try_from_rules` with `--items all` surface), extracts
  `model::OutlineItem`/`OutlineMember` entries, and renders navrust's
  shaped text from the typed model. No `ast-grep` subprocess (and no
  npm-wrapper/postinstall overhead) is used.

Readiness: every racli reply carries `BackendStatus`
(`racli::backend_status`, metadata key `racli-backend`: `Ready` /
`Indexing` / `Error(msg)` / `Unknown`). Before each query the daemon waits
for ready by polling `GetVersion` until `Ready` (status transitions are
logged to the daemon's stderr), up to the 120s query deadline; a reply that
still arrives while `Indexing` triggers one re-wait + retry, and
`Error(msg)` becomes `BACKEND_FAILED`. Expiry of the deadline is
`INDEXING_TIMEOUT`.

## Binaries / subcommands

One binary, `navrust`:

| Command | What it does |
|---|---|
| `navrust serve [--detach \| -d]` | Long-lived daemon, started manually in the workspace root (`navrust serve --help` prints usage without starting it). `--detach`/`-d` spawns the current executable as a new-session daemon with stdin null and stdout+stderr appended to `<state_dir>/daemon.log`, writes `<state_dir>/daemon.pid`, waits up to 15s for the socket to answer a handshake, and prints root/socket/pid/log. Supervises one `racli server` child, owns logging + budget shaping. Listens on `/tmp/navrust-<first16hex(sha256(canonical_root))>.sock` (or `NAVRUST_SOCKET`). SIGTERM/SIGINT stop it cleanly (SIGTERM to racli, which shuts rust-analyzer down), remove the socket and remove the pidfile if it still contains this pid. |
| `navrust daemon start\|stop\|status` | `start` is the same as `serve --detach`; `stop` reads the pidfile, verifies `/proc/<pid>/cmdline` looks like navrust, sends SIGTERM via rustix and waits up to 5s for exit/socket removal; `status` probes the daemon handshake and prints running/not-running with root/socket/pid/log paths (exit 0 if running, 1 if not). |
| `navrust mcp` | Thin stdio MCP frontend implementing MCP **2026-07-28** only (stateless per-request `_meta`, `server/discover`, `tools/list`, `tools/call`; no legacy handshake). Proxies tool calls to the daemon over the unix socket; never spawns RA directly. Loads `navrust.toml` at startup (disabled tools, `[daemon] auto_start`). On a tools/call `DAEMON_DOWN` (connect failure only), starts one detached daemon if auto-start is enabled, waits for the handshake, and retries the call once; never auto-starts from `navrust call`. If the daemon is unreachable and auto-start is disabled/fails it returns a structured `DAEMON_DOWN` error naming the fix (`navrust mcp --help` prints usage without starting it). |
| `navrust call <tool> '<json-args>'` | Debug CLI hitting the same daemon/core/log/budget path. Loads/validates `navrust.toml` at startup. |
| `navrust gain [--since <dur>] [--format json]` | Aggregates the JSONL logs: per-tool calls, raw/returned chars, saved %, truncations, errors and latency p50/p95. Reads logs from the configured `[logging] dir` layout. Durations: `30m`, `24h`, `7d`, `1w`, combinable like `1h30m`. |
| `navrust init [--force]` | Writes the commented default `navrust.toml` template at the resolved workspace root, prints the path and next-step hint; refuses to overwrite an existing file unless `--force`. |

### Start / stop

Run the daemon detached with its output going to a persistent log file. Either
use the built-in detach mode:

```sh
cd /path/to/rust-workspace
navrust serve --detach        # or: navrust daemon start
navrust daemon status
navrust daemon stop
```

or start it yourself in the background (the daemon's output should go to a
file, not a short-lived pipe):

```sh
cd /path/to/rust-workspace
setsid nohup navrust serve >/tmp/navrust-serve.log 2>&1 </dev/null &
# wait for the socket, then in another terminal:
navrust call symbol_search '{"query":"RunConfig"}'
```

Piping the daemon's output into a short-lived consumer (for example
`navrust serve 2>&1 | head -20`) is **not recommended**: once the consumer
exits, the daemon's stderr pipe closes. NavRust's logging ignores closed-pipe
write errors and keeps serving, but normal operation should send daemon output
to a persistent log file (or run it in the foreground with Ctrl-C). Stop it
with `navrust daemon stop`, or `kill -TERM <daemon pid>` (or Ctrl-C in the
foreground); SIGTERM/SIGINT shut down the supervised racli/rust-analyzer child
and remove the socket. Restart it by running `navrust serve` (or `navrust
daemon start`) again in the same workspace root. `navrust serve --help` and
`navrust mcp --help` print usage and exit 0 without starting anything; unknown
arguments and other usage errors exit 2.

Register the MCP frontend with your agent (OpenCode `opencode.jsonc`):

```jsonc
{
  "mcp": {
    "servers": {
      "navrust": {
        "type": "local",
        "command": ["/path/to/navrust", "mcp"],
        "cwd": "/path/to/rust-workspace"
      }
    }
  }
}
```

### MCP protocol (2026-07-28 only)

`navrust mcp` implements **only** the MCP `2026-07-28` stateless protocol
([specification](https://modelcontextprotocol.io/specification/2026-07-28/)).
There is no backward-compatibility or dual-era code: the legacy `initialize`
handshake, `notifications/initialized`, `ping`, `logging/setLevel` and
`subscriptions/listen` are not implemented and return JSON-RPC `-32601`
(Method not found) when sent as requests. Roots, Sampling and Logging are
not implemented.

**Per-request `_meta` (stateless).** Every request must carry
`params._meta` with:

- `io.modelcontextprotocol/protocolVersion` — required string; only
  `"2026-07-28"` is accepted.
- `io.modelcontextprotocol/clientCapabilities` — required JSON object
  (`{}` is valid).
- `io.modelcontextprotocol/clientInfo` — optional `{name, version}` (both
  strings when present).

Missing or malformed required fields return JSON-RPC `-32602` (Invalid
params). An unsupported `protocolVersion` returns JSON-RPC `-32022`
(`UnsupportedProtocolVersionError`) with
`error.data = {"supported": ["2026-07-28"], "requested": "<client value>"}`.
Every result includes
`_meta["io.modelcontextprotocol/serverInfo"] = {"name": "navrust", "version": "0.1.0"}`.

**Methods:**

- `server/discover` — returns `DiscoverResult` with `resultType: "complete"`,
  `supportedVersions: ["2026-07-28"]`,
  `capabilities: {"tools": {"listChanged": false}}`, `_meta.serverInfo`,
  `instructions` (brief agent guidance), `ttlMs: 3600000` and
  `cacheScope: "public"`.
- `tools/list` — returns `resultType: "complete"`, the 15 tool definitions in
  deterministic order minus any `[tools] disabled` entries, `ttlMs: 3600000`,
  `cacheScope: "public"`, and `_meta.serverInfo`.
- `tools/call` — returns `resultType: "complete"`, `content`, `isError` and
  `_meta.serverInfo`. Unknown tools and tool execution errors are reported in
  the result with `isError: true` (same text/JSON shape as before). Any
  `_meta` inside `arguments` is stripped before the call reaches the daemon.

Since `tools.listChanged` is `false`, no list-changed notifications are
emitted. Notifications (messages without an `id`) never receive a response.
JSON parse errors return `-32700`; unknown methods with an `id` return
`-32601`. Tool calls run concurrently (blocking daemon calls execute via
`tokio::task::spawn_blocking`) while responses are still written in request
order. Input lines are bounded to 8 MiB (`MAX_MCP_LINE_BYTES`); an oversized
line gets JSON-RPC `-32600` and the frontend keeps serving subsequent lines.

### Environment overrides

- `NAVRUST_CONFIG` — exact `navrust.toml` path; missing/invalid is an error
  and never silently falls back to discovery/defaults.
- `NAVRUST_SOCKET` — daemon socket path (wins over the derived hashed path).
- `NAVRUST_ROOT` — workspace root (wins over `cargo metadata` resolution and
  bounds config discovery).
- `NAVRUST_RACLI_BIN` — explicit path to the `racli` binary spawned as
  `racli server`. When unset/empty, `racli` is resolved from `PATH` (via
  `which`) and then the bare `racli` name is used.
- `NAVRUST_AUTO_START` — `0`/`1` override for `[daemon] auto_start` in the
  `navrust mcp` frontend.
- `RACLI_UNIX_SOCKET` — honoured by the racli library client when locating
  the supervised server's socket (`racli::utils::unix_socket_path_for_dir`).

Workspace root resolution: `NAVRUST_ROOT`, else the typed
`cargo_metadata` crate (0.23.x, `MetadataCommand::no_deps().exec()` →
`Metadata.workspace_root`), else canonical cwd on metadata error. The binary
entry paths resolve the workspace root once and pass it as a hint to config
discovery, so `cargo metadata` is not run twice per process. The daemon
announces its root in a versioned NDJSON handshake
(`{version, root}` / `{version, root, ok}`) over the unix socket; the MCP
frontend and `call` derive the root the same way and report
`ROOT_MISMATCH` (showing both roots) if the daemon serves a different root.
Internal daemon↔frontend protocol: newline-delimited JSON
(`DaemonRequest{id,tool,args}` → `DaemonResponse{id,ok,text|error}`).

## Configuration (`navrust.toml`)

Per-project configuration lives in `navrust.toml` at the workspace root.
It is loaded **once at startup** by `navrust serve`, `navrust mcp`,
`navrust call` and `navrust gain`; **restart the daemon and MCP frontend after
editing the file**. `navrust init [--force]` writes the commented template at
the resolved workspace root (refuses to overwrite unless `--force`) and prints
the path plus next-step hint.

### Discovery and precedence

1. `NAVRUST_CONFIG` — exact path. If set but missing, unreadable or invalid,
   startup fails with an error (never silently falls back).
2. Otherwise walk from the current directory upward, stopping at and
   including the Cargo workspace root (or `NAVRUST_ROOT` when set), and use the
   first `navrust.toml` found. If no Cargo workspace resolves, walk from the
   current directory upward to the filesystem root.
3. Built-in defaults (identical to the template below).

Existing environment overrides still take precedence over config where they
already exist: `NAVRUST_ROOT`, `NAVRUST_SOCKET`, `RACLI_UNIX_SOCKET` (racli
library).

Strict validation: unknown keys are errors, invalid values are errors naming
the config file path and key, and no invalid setting silently falls back to a
default. `version = 1` is required.

### Schema

```toml
# navrust.toml — per-project NavRust configuration (commit this)
version = 1

[budgets]
max_chars = 8000               # default for any tool call that omits max_chars; >= 1
max_chars_cap = 32000          # clamp cap for per-call max_chars; >= max_chars

[outline]
depth = 2                      # default depth when outline omits it; 1..3
imports = false                # default when outline omits it
tests = false                  # default when outline omits it
visibility = "all"             # default when outline omits it; "all" | "public" | "private"

[daemon]
auto_start = true              # allow `navrust mcp` to start a detached daemon on DAEMON_DOWN

[grouping]
test_globs = ["**/tests/**", "**/test/**", "**/tests.rs", "**/test_*.rs", "**/*_test.rs", "**/*_tests.rs"]
                                     # path patterns (relative to workspace root) classifying paths as tests;
                                     # in addition to inline #[cfg(test)]/test-module range detection; non-empty valid globs

[tools]
disabled = []                  # tool names hidden from tools/list AND rejected on tools/call

[logging]
# dir = "~/.local/state/navrust"   # optional base state dir (default: $XDG_STATE_HOME/navrust or ~/.local/state/navrust)
retention_days = 30              # prune YYYY-MM-DD.jsonl older than N days; 0 = keep forever
```

### Behavior notes

- **`[budgets]`** — every tool uses `max_chars` when the argument is omitted
  and clamps explicit values to `max_chars_cap`. The hard floor stays
  `MIN_MAX_CHARS = 1000` (a configured value below 1000 is still clamped up to
  1000). Built-in values are 8000 / 32000.
- **`[outline]`** — applied when `outline` omits `depth`, `imports`, `tests`
  or `visibility`; explicit tool arguments override them.
- **`[daemon] auto_start`** — default `true`; when `navrust mcp` gets
  `DAEMON_DOWN` (connect failure only) on `tools/call`, it starts at most one
  detached daemon (serialized across parallel calls), waits for the socket
  handshake and retries the call once. `NAVRUST_AUTO_START=0` disables it;
  `NAVRUST_AUTO_START=1` enables it. `navrust call` never auto-starts.
- **`[grouping] test_globs`** — workspace-relative path patterns compiled and
  matched with `globset` (`GlobBuilder`/`GlobMatcher`, forward-slash
  normalized, case-sensitive, `literal_separator=false`, so `*` is not stopped
  by separators and `**` spans directories; `**/tests/**` matches nested
  paths). Matching paths classify as `tests` before `bench`/`src` checks. The
  default list encodes the historical `tests`/`test` directory and
  `tests.rs`/`test_*.rs`/`*_test.rs`/`*_tests.rs` basename rules, and custom
  lists replace the default list. Inline `#[cfg(test)]`/test-module line-range
  detection stays unchanged. The list must be non-empty and every entry a
  non-empty valid glob.
- **`[tools] disabled`** — names must be known tools; disabled tools are
  omitted from `tools/list` and `tools/call` returns a structured tool error
  with `isError: true`, code `TOOL_DISABLED`, naming the tool and saying it is
  disabled in `navrust.toml` (hint names the resolved config path). The daemon
  rejects them too (`navrust call`).
- **`[logging] dir`** — optional base state directory. The final log directory
  keeps the existing layout `<base>/<root-hash>/<YYYY-MM-DD>.jsonl`; the daemon
  writes there and `navrust gain` reads the same resolved directory. The
  default base comes from `etcetera`'s XDG strategy: `$XDG_STATE_HOME/navrust`
  when set, else `~/.local/state/navrust`; a leading `~`/`~/` is expanded via
  the home directory, relative paths resolve against the workspace root, and
  absolute paths are used as-is.
- **`[logging] retention_days`** — default `30`; `0` keeps logs forever. At
  daemon startup and on date rollover in the daemon append path, only files
  named `YYYY-MM-DD.jsonl` in `<state_dir>/` older than the retention window
  are deleted; `daemon.log`, pidfiles and other files are never touched.
  Appends are serialized and written as one `json\n` buffer to an `O_APPEND`
  file so concurrent connections cannot interleave partial lines.

## Tools (read-only, exactly these fifteen)

All responses are shaped **text**: metadata lines first
(`total: N`, `showing: X of Y`, `truncated: true/false`, `cursor: <opaque>`
when truncated), then extra header lines, group counts, then items, one per
line. Budgets: default `max_chars` from `[budgets] max_chars` (built-in 8000),
per-call `max_chars` clamped to [1000, `[budgets] max_chars_cap`] (built-in
32000); the cap applies to the shaped text and totals are always shown.
Pagination cursor = base64url(JSON `{v:2, off, qhash, total, fp}`), `qhash`
over (tool, normalized args incl. filters, excl. `max_chars`/`cursor`) and
`fp` the result-set fingerprint (ordered `(uri/line/col)` tuples for location
lists, rendered-line hash for outline, source-text SHA-256 + rendered-line
hash for source pages). The backend query is re-run per page; a changed
query, total or fingerprint (even with the same total) yields `STALE_CURSOR`
with expected/actual prefixes. Pages are disjoint and in backend order.

1. **`outline(path, depth?, imports?, tests?, visibility?, kind?, pattern?, max_chars?, cursor?)`**
   — ast-grep-outline in-process, progressive disclosure:
   - `depth` 1|2|3, **default 2**:
     - `1`: top-level types/modules only with grouped summaries, e.g.
       `L2183-2218 struct Ledger · impl Ledger: 146 methods`; impls are
       grouped by self type with member counts and the remaining top-level
       categories are summarized with counts and ranges; imports are only a
       summary.
     - `2`: all retained top-level items plus member names (no signatures).
     - `3`: plus signatures (member line format
       `  Parent.member L<start>-<end> <kind>: <signature>`).
   - `imports` bool, **default false**: include/exclude `use` items.
   - `tests` bool, **default false**: include/exclude test modules/items and
     test files using the classifier/ranges (`tests.rs`, `tests/` dir,
     `#[cfg(test)]`, `mod tests`/`*_tests`).
   - `visibility` `all|public|private`, **default all**: `public` keeps
     top-level items with a `pub` modifier (impl blocks are always containers)
     and members with `pub`; `private` is the inverse. Filters apply at every
     depth; a container is kept when itself or any retained member matches.
   - `kind`: optional CSV filter using outline kinds
     `struct, enum, trait, impl, function, method, type, const, static, mod,
     field, enumMember` (model aliases such as `interface`, `object`,
     `constant`, `typeParameter`, `variable`, `module` accepted).
   - `pattern`: optional regex over item/member names; a container is retained
     when its own name matches (all members kept) or when matching members
     exist (only matching members kept).
   - Ranges are always shown as `L<start>-<end>`.
2. **`symbol_search(query, scope?, max_chars?, cursor?)`** —
   `Client::search_with_options` (workspace scope by default;
   `scope: "workspace-and-dependencies"` optional). One line per symbol:
   `name [KIND] path:line:col`. Duplicate results are removed.
3. **`definition(target, hover=true, source=false, kind?, glob?, max_chars?, cursor?)`** —
   resolves definitions (typed `find_definition` at the resolved
   definition position(s)); with `hover` the signature is extracted from
   the hover markdown, with `source` the whole numbered source is shown
   instead, one output line per item and paginated losslessly (oversized
   single lines are emitted whole, never silently dropped). `target` is
   `{"symbol": "Ledger::apply_funding"}` XOR
   `{"path": "...", "line": 3156, "character": 12}` (1-based API);
   optional `kind`/`glob` may accompany either form.
4. **`references(target, kind?, glob?, max_chars?, cursor?)`** —
   `find_references` at the resolved definition. Locations are deduplicated by
   `(uri,start,end)` before counting/grouping/pagination, then the declaration
   location is excluded from items and from `total` and shown as a separate
   header line `definition: path:line:col Name [KIND]`. Results are grouped
   `src`/`tests`/`bench`/`other` with per-group counts first, then
   `path:line:col: <source line>` locations. Tests classification covers a
   `tests`/`test` path segment, a `tests.rs`/`test_*.rs`/`*_test.rs`/
   `*_tests.rs` basename, or any line inside a `tests`/`test_*`/`*_tests`
   module or `#[cfg(test)]` item (per-file ranges from the in-process outline,
   cached by file content hash).
5. **`symbol_source(target, kind?, glob?, max_chars?, cursor?)`** —
   complete item source via the same `definition_details` source path and
   line-paginated output as `definition source=true` (identical line stream
   and cursor fingerprint; source SHA-256 included so a file change
   mid-pagination gives `STALE_CURSOR`).
6. **`callers(target, depth=1, kind?, glob?, max_chars?, cursor?)`** —
   racli call hierarchy incoming only via typed `Client::prepare_call_hierarchy`
   + `Client::incoming_calls`; `depth` clamped to [1, 3]. Results are
   deduplicated by caller location, the target itself is excluded and self
   calls are reported as `recursive: true (N self-call sites)`; the root is
   shown as a `center:` header line. Grouped `production:`/`tests:` (plus
   `external:` for non-workspace paths) with counts first; lines are
   `name path:line:col`.
7. **`callees(target, depth=1, kind?, glob?, max_chars?, cursor?)`** —
   racli call hierarchy outgoing only (`Client::outgoing_calls`), same depth
   clamp, dedup and headers. Workspace callees are grouped
   `production:`/`tests:`; non-workspace std/dependency toolchain paths go to
   a separate `external:` group so core-library noise does not swamp
   workspace callees.
8. **`implementations(target, kind?, glob?, max_chars?, cursor?)`** —
   typed `Client::find_implementations`. Ambiguous symbol names (`Venue`:
   trait vs `BacktestError::Venue`) return `AMBIGUOUS` unless `kind`/`glob`
   narrows them (`kind: "trait"` normalizes to racli's `INTERFACE`). Grouped
   `src`/`tests`/`bench`/`other` with counts first; each item shows the impl
   location plus the `impl Trait for Type` source text. Test-scope ranges
   classify e.g. `impl Venue for FaultVenue` at
   `crates/backtest/src/engine.rs:7701` as `tests`.
9. **`context(target, include?, max_chars?)`** — composite one-call context.
   `include` is a subset of `signature, documentation, source, callers,
   callees, references, implementations, tests` (default
   `["signature","documentation","callers","tests"]`), always rendered in that
   canonical order. `callers` is production callers only; `tests` groups test
   callers by test file with function names; `references` is group counts only;
   `source` is a bounded excerpt; `implementations` is counts + first few.
   **Not cursor-paged:** continuations go through the specialized paginated
   tools; see Budget policy below.
10. **`impact(target, depth=1, kind?, glob?, max_chars?, cursor?)`** — what is
    affected before editing. `depth` is 1 (default) or 2. Header reports
    `production_callers`, `test_coverage` and `direct_files_affected`;
    depth 2 adds bounded `first_caller <- its callers` second-order lines. For
    type/trait targets it also reports implementations and reference counts by
    group. Cursor-paginated.
11. **`module_tree(crate? | path?, depth=2, max_chars?, cursor?)`** — nested
    module tree / responsibilities. Provide exactly one of `crate` (workspace
    crate name) or `path` (directory/file); omit both for a workspace summary
    (one line per crate with src path + file/line counts). `depth` defaults to
    2 and is clamped to [1,6]. Walks `.rs` files (skips `target/`), summarizes
    each file with `lines=N` and top-level symbols/impl method counts via the
    in-process outline, and marks test files/modules `[tests]`. Handles
    `mod.rs` plus submodule directories. Cursor-paginated.
12. **`dependencies(crate?, reverse=false, depth=1, max_chars?, cursor?)`** —
    workspace crate dependencies from `cargo_metadata`'s typed `Resolve` graph
    (never parse `cargo tree` text). Omit `crate` for a workspace summary.
    Forward edges are `dependent -> dependency`; `reverse=true` walks crates
    depending on it. `depth` defaults to 1, clamped [1,4]. Workspace-internal
    edges are sorted; external deps are summarized as `external: N`.
    Cursor-paginated.
13. **`diff_context(base=HEAD, paths?, max_chars?, cursor?)`** — changed symbols
    and affected callers before committing. Runs `git diff -U0 <base> --
    '*.rs'` in the workspace root, maps hunks to enclosing outline symbols,
    and reports `path:start-end Name [KIND]` with production/test caller
    counts and up to 5 listed callers per symbol. Untracked `.rs` files are
    marked `[untracked]`. Empty diff returns a clear `no changes` message;
    non-git repos return a structured error. Cursor-paginated.
14. **`text_search(query, fixed_string=false, case=smart, glob?, max_chars?, cursor?)`**
    — in-process ripgrep-library text search (`grep-searcher` `SearcherBuilder`
    + a custom `Sink` counting every match in one full pass,
    `grep-regex` `RegexMatcherBuilder`, `ignore` `WalkBuilder`, `globset`).
    Walks all workspace text files honoring `.gitignore` and skipping hidden
    files, `.git/` and `target/`; `glob` filters workspace-relative paths
    (`crates/accounting/**`, `*.md`). `case` is `smart` (default;
    case-insensitive unless the query has an uppercase literal), `sensitive`
    or `insensitive`; `fixed_string` makes the query literal. Output header is
    `total: N matches in M files`, `showing: X of N`, `truncated`, optional
    `cursor`, then group counts (`src`/`tests`/`bench`/`other` via the fixed
    classifier including inline test ranges) and items grouped by group, then
    by file with per-file counts; each match is `path:line:col: <line text>`
    with the line text trimmed and capped at 200 chars (marked `[trimmed]`).
    Cursor v2 includes the result-set fingerprint (same-count changed results
    ⇒ `STALE_CURSOR`). Empty result prints `0 matches`. **`raw_chars` for
    `text_search`:** the sum over every matching line of that line's character
    count excluding its line terminator, measured before trimming/capping and
    before budget slicing.
15. **`changes_since(base=HEAD, paths?, max_chars?, cursor?)`** — changed
    symbols since a git revision (default `HEAD`, same as `diff_context`).
    Reuses the `diff_context` hunk→symbol mapping and returns changed symbols
    grouped by file with production/test caller counts; optional
    comma-separated `paths` prefix filter. Empty diff reports
    `no changes since <base>`. Cursor-paginated.

**Diagnostics (deferred, not implemented):** the pinned racli 0.4.0 typed
client has no diagnostics RPC (see the context-assembly notes below), and
there is no warm cached diagnostics path available cheaply; `diagnostics` is
therefore not a tool.

**Ambiguity:** for a symbol target, definitions are resolved first. More
than one *distinct* definition location ⇒ `AMBIGUOUS` error listing up to
10 candidates (`name [kind] path:line`) with a hint to add `kind`/`glob`
or use a position target — navrust never silently picks one. Zero ⇒
`NOT_FOUND`. Position targets skip this check; `symbol_search` is exempt.
`kind` is matched case-insensitively against racli's `SymbolKind` display names
(`STRUCT`, `FUNCTION`, `METHOD`, `INTERFACE`, `ENUM`, `ENUM_MEMBER`, ...);
friendly aliases (`trait`→`INTERFACE`, `const`→`CONSTANT`, etc.) are
normalized.

### Logging & `raw_chars`

The daemon appends one JSONL record per query (success or error) to
`<[logging] dir or $XDG_STATE_HOME/navrust or ~/.local/state/navrust>/<root-hash>/<YYYY-MM-DD>.jsonl`
(daemon-local date): `ts, tool, target` (symbol name, query or `path:line` —
never code bodies), `raw_chars, returned_chars, truncated, latency_ms,
error_code`. Detached daemons keep their process output in `daemon.log` and
their pid in `daemon.pid` under the same `<root-hash>/` directory. **raw_chars definition:** uniformly for all tools, the length of the rendered pre-budget
text (all item lines before pagination/shaping); for `text_search` it is the
sum of matched line lengths as documented above. On backend failure it is 0.

## Error codes

Error shape everywhere: `{"error": {"code", "message", "hint"}}` (in MCP
tool error content as JSON text; in the daemon protocol as a typed field;
`call` prints it to stderr and exits 1).

| Code | Meaning |
|---|---|
| `AMBIGUOUS` | Symbol resolved to >1 distinct definitions; candidates listed. |
| `NOT_FOUND` | No definition/references/outline items found. |
| `INVALID_TARGET` | `target` is not exactly one of the symbol/position forms. |
| `INVALID_ARGS` | Other argument problems (bad `scope`, `max_chars`, unknown tool…). |
| `TOOL_DISABLED` | Tool is listed in `[tools] disabled` in the active `navrust.toml`; hidden from `tools/list` and rejected on `tools/call`/`call`. |
| `INVALID_CURSOR` | Cursor undecodable, wrong version, or offset out of range. |
| `STALE_CURSOR` | Cursor issued for a different query, or the re-run total/result fingerprint changed (expected vs actual shown; fingerprint prefix included). |
| `DAEMON_DOWN` | Frontend/`call` cannot reach the daemon (connect failure); hint names `navrust serve` in the workspace root. |
| `DAEMON_NO_RESPONSE` | Daemon accepted the connection at the socket but closed it without a response (post-connect handshake/request write or read failure, EOF, or empty reply). Hint points to the daemon's stderr/log and `navrust serve`; a closed stdout/stderr pipe can break a running daemon. |
| `ROOT_MISMATCH` | Daemon serves a different workspace root than this process resolved (both shown). |
| `BACKEND_FAILED` | racli failed (after one supervised-server restart for transport failures), outline extraction failed, or RA reported `BackendStatus::Error`. |
| `INDEXING_TIMEOUT` | Backend not ready / query exceeded the 120s deadline; retryable. |
| `PROTOCOL_ERROR` | Daemon handshake/protocol mismatch; restart `navrust serve`. |

## Correctness and semantic navigation

- Classification: `src/**/tests.rs` and `test_*.rs` etc. are `tests`; inline
  test scopes (`#[cfg(test)] mod submission_tests`, `mod tests`) are detected
  from 1-based line ranges with a per-file cache keyed by file content hash.
  Detection uses the tree-sitter AST, so text inside string literals and
  comments is ignored. Residual limitations: a combined predicate such as
  `#[cfg(all(test, feature = "x"))]` or an inline test function without
  `#[cfg(test)]` is still not detected.
- Dedup: every location list is deduplicated by `(uri,start,end)` before
  counting, grouping, fingerprinting or pagination.
- References: the declaration is never an item or part of `total`; the
  `definition:` header line is emitted separately and reference counts exclude
  the declaration.
- Lossless source paging: `definition source=true` paginates output lines; a
  single over-budget source line is emitted whole rather than silently
  truncated (`AllowFull`), and the cursor fingerprint includes the source SHA-256
  so an edit mid-pagination returns `STALE_CURSOR`.
- Cursor v2: `{v:2, off, qhash, total, fp}`; old v1 cursors are rejected as
  `INVALID_CURSOR`.
- Semantic tools: `symbol_source`, `callers`, `callees`, `implementations`;
  outline progressive disclosure (default depth 2, imports=false,
  tests=false, visibility=all, kind/pattern filters). All share the same
  shaped-text, budget, cursor-v2 fingerprint and JSONL logging contract.

## Context assembly

- **`context`** is the composite headline tool ("one semantic question per
  tool call") and is **not cursor-paged**. Its deterministic budget policy:
  - metadata + definition header + `signature` are prioritized;
  - remaining sections share the post-header budget by water-filling (the
    largest rendered section loses its last line first), so smaller sections
    are not starved;
  - hard caps: documentation 6 lines, source 12 lines, callees 20, impls 5;
  - a `continuation:` section names every clipped/omitted requested section
    with counts and the follow-up tool (`source` -> `symbol_source`,
    `references` -> `references`, `callers`/`tests` -> `callers`, `callees`
    -> `callees`, `implementations` -> `implementations`), e.g. `source
    available (97 lines) via symbol_source`, `callers detail clipped: 3 of 8
    shown via callers`;
  - any clipping sets `truncated: true`.
- **`impact`** depth is strict 1 or 2 (other values -> `INVALID_ARGS`).
  Direct files affected combine production callers, test callers and (for
  type/trait targets) implementation files. Second-order callers are capped at
  20 with a continuation note.
- **`module_tree`** uses `cargo_metadata` (no-deps) to map a crate name to its
  lib/bin source directory; workspace summary sorts crates by name.
  Per-file summaries cap at 40 top-level symbol tokens with `+K more`.
- **`dependencies`** builds a pure `DepGraph` (`workspace` set + `dependent ->
  dependency` edges) from `Metadata::resolve.nodes[*].dependencies`; BFS is
  level-bounded and sorted. External packages are counted (distinct names),
  never listed individually (schema kept minimal, no `external` flag).
- **`diff_context`**: hunks are mapped to the most specific
  enclosing outline span (a method beats its impl block; a field beats its
  struct). Hunk changes with no outline symbol are shown as `path:start-end
  <unmapped> [NONE]`; caller resolution failures are shown inline rather than
  killing the whole query.
- **Diagnostics decision:** deferred. Evidence: pinned `racli = "=0.4.0"`
  `racli::client::Client` exposes only `get_version`, `search`,
  `search_with_options`, `find_definition`, `find_implementations`,
  `find_references`, `rename`, `prepare_call_hierarchy`,
  `document_symbols`, `incoming_calls`, `outgoing_calls`, `hover` (src/client.rs);
  `RacliBackend` mirrors the same list (src/racli_backend.rs). There is no
  diagnostics RPC; `racli::lsp_events` consumes LSP events inside the racli
  server, and obtaining diagnostics would require a fresh full `cargo
  check`/`clippy` in the query path (multi-minute, not warm/cached), which
  violates the cheap/correct decision rule.
## text_search and token efficiency

- **Stateless per-call delivery.** Every tool call returns full budgeted
  content. There is no session id, delivery history or stubbing; identical
  repeated calls both return fresh content.
- **Daemon-global content-keyed caches:** `test_ranges_cache` stores
  test-scope line ranges per workspace path validated by the file's SHA-256
  (re-parsed only when the hash changes), and `outline_spans_cache` stores
  outline symbol spans per `(path, file SHA-256)` (bounded to 4096 entries).
  Both are fields of the single daemon `BackendState`. RA responses are not
  cached across differing code states.
- **`navrust gain`:** text and JSON (`--format json`) report per tool and in
  `total`: `calls`, `raw_chars`, `returned_chars`, `saved_pct`, `truncations`,
  `errors`, `latency_p50_ms`, `latency_p95_ms`; `--since` filters records by
  time. The text output ends with a `totals:` block.
- **Benchmark suite:** implemented under `bench/` (see "Benchmark suite"
  below); shell-command compression remains future work.

## Benchmark suite

`bench/` contains a reproducible navigation benchmark. Run it against any
Rust workspace from the repository root with:

```sh
bench/run --root /path/to/workspace
```

The runner (`src/bench/runner/`, binary `src/bin/navrust-bench.rs`) starts a
fresh `navrust serve` daemon in the target workspace, runs each task across
the `shell`, `navrust_tools` and `navrust_context` arms, scores expected
answer items by substring matching, evaluates data-driven budgets from
`bench/tasks.json`, writes `bench/reports/<date>/report.md` + `report.json`,
stops the daemon with SIGTERM and exits non-zero on any budget failure. The
target workspace is only queried read-only; the runner fails clearly if the
workspace HEAD differs from the verified `workspace_head` in
`bench/tasks.json`. The committed `bench/tasks.json` is a small synthetic
example using a fictional `crates/demo` crate. Metrics and the exact metric
formulas are documented in `bench/README.md` and implemented/tested in
`src/bench/metrics.rs` (`tests/bench_metrics.rs`).

## Module layout

- `src/core/{mod,args,classify,cursor,error,page,path,process,target}.rs` —
  domain errors, hashing, cursor v2/shaping, target/classification helpers and
  their unit tests.
- `src/config.rs` — `navrust.toml` schema/defaults/validation, discovery
  precedence with workspace-root hints, XDG state-dir resolution, `navrust
  init` template and disabled-tool error.
- `src/daemon/{mod,protocol,log,client,server,lifecycle}.rs` — daemon, client
  protocol, JSONL logging/retention and detached lifecycle (`serve --detach`,
  `daemon start|stop|status`, pidfile, handshake probe).
- `src/mcp/{mod,schemas,protocol,stdio}.rs` — stdio MCP frontend for the
  2026-07-28 stateless protocol (`server/discover`, `tools/list`,
  `tools/call`, `_meta` validation, concurrent in-flight calls with ordered
  responses, bounded input lines, auto-start), with `schemas.rs` loading the
  15 tool schemas from `templates/mcp/tools.json`.
- `src/gain.rs` — JSONL aggregation and per-tool/total gain metrics.
- `src/output.rs` — non-panicking stderr/stdout helpers (`logline!`, `out!`,
  `outln!`) that ignore closed-pipe write errors.
- `src/text_search.rs` — in-process ripgrep-library `text_search`.
- `src/backend/{mod,state,supervisor}.rs` — backend state, racli child/client
  supervision, `execute_tool` and shared tool outcome.
- `src/backend/outline/{mod,extract,render}.rs`,
  `src/backend/navigation/{mod,search,definition,references,call_hierarchy,implementations,hover}.rs`,
  `src/backend/diff/{mod,git,entries,tool}.rs`, plus
  `{resolve,semantic,context,impact,module_tree,dependencies,changes_since}.rs`
  — one concern per module (target resolution/classification, outline,
  navigation tools, shared semantic collectors, `context`, `impact`,
  `module_tree`, `dependencies`, `diff_context`/diff entries, and git-base
  `changes_since`).
- `src/bench/runner/{mod,options,exec,report}.rs` +
  `src/bench/{mod,metrics}.rs` + `src/bin/navrust-bench.rs` — benchmark
  metrics, task options, live daemon orchestration, report generation. Task
  definitions and budgets live in `bench/tasks.json`; usage and metric
  definitions are in `bench/README.md`.
- `templates/navrust.toml` — canonical `navrust.toml` template included by
  `src/config.rs` and mirrored verbatim in the Schema section above.
- `templates/usage.txt` — CLI usage/help text included by `src/main.rs`
  (with the crate version substituted at runtime).
- `templates/mcp/instructions.md` and `templates/mcp/tools.json` — MCP
  server instructions and the 15 tool schemas included by `src/mcp/`.

## Development

```sh
cargo test            # 125 tests: 34 library unit + 5 main unit + 86 integration tests (no RA needed)
cargo install --path . --locked
```


## Recorded future backend decisions (documented, not built)

- **`module_deps` via cargo-modules, filtered at the source:** the
  cargo-modules `analyzer` module is `pub(crate)` — there is no public
  typed graph API (public surface is only `command` + `options`). Future
  work must therefore use the cargo-modules dependencies command's filter options
  (upstream `src/command/dependencies/filter.rs`) to focus a module or
  subgraph *before* rendering — via the lib command call or CLI flags —
  and parse only the focused DOT edges. Whole-crate DOT must never be
  returned (measured 706k chars / 3138 edges for the accounting crate).
- **`expand` via targeted cargo-expand subprocess:** cargo-expand is a
  binary-only crate (no lib target). `expand` = targeted subprocess
  `cargo expand -p <pkg> --lib <item>` (measured working on the pinned
  toolchain, no nightly needed), then parse the expanded source with
  ast-grep-core and slice out only the requested item's node range before
  budgeting. Never whole-crate expansion into context.
- **`text_search` via ripgrep libraries in-process:**
  `grep-searcher` (`SearcherBuilder` + a custom `Sink` counting ALL matches in
  one pass over every file), `grep-regex` (`RegexMatcherBuilder`: smart-case,
  fixed-string), `ignore` (`WalkBuilder`: gitignore-aware traversal, hidden
  skipped, `.git/`/`target/` skipped) and `globset` (path filter). Same
  response contract as other tools: totals first (matches and file count),
  grouped by group and by file with per-file counts, 8k default budget
  clamped [1000, 32000], cursor v2 with result-set fingerprint
  (`STALE_CURSOR` on changed results), JSONL logging and gain accounting.
  Rationale: a literal/doc/config-text fallback and a disciplined replacement
  for shell `rg` dumps; the semantic tools remain preferred for code
  questions.

## Non-goals

- Non-goals: module-deps/expand/deps tools, multi-root daemon, crates.io
  publishing.
- Not in this package: shell-command compression and `diagnostics`
  (deferred pending a cheap warm racli API). The benchmark suite is
  implemented under `bench/`.

## Backend decisions and notes

- All backends are libraries: racli via the pinned library client
  (`racli = "=0.4.0"`, no CLI subprocess per query) and outline via
  `ast-grep-outline/core/language = 0.51.4` in-process (no `ast-grep` CLI or
  subprocess required). Root resolution and dependency queries use the
  `cargo_metadata` crate (0.23.x) typed API.
- Position targets: the API is 1-based; the library converts to LSP
  0-based internally (`TargetSpec::Position` carries 0-based values, as
  does `Client::find_definition/find_references/hover`).
- `kind`/`glob` are accepted beside `target` (top level) or inside it;
  for position targets they are accepted but have no filtering effect
  (name-resolution filters only, as in racli).
- The MCP frontend speaks MCP **2026-07-28** JSON-RPC directly over stdio
  (`server/discover`, `tools/list`, `tools/call`, stateless per-request
  `_meta`) rather than via an MCP SDK crate; there is no legacy `initialize`
  or `ping` support. Tool-error content keeps the
  `{"error":{code,message,hint}}` shape with `isError: true`.
- `references` emits the declaration as a separate `definition:` header line
  (never an item or part of `total`); earlier builds counted the declaration
  header item and the declaration location in the total.
- `definition` with `source=true` shows the numbered source *instead of*
  the extracted hover signature; `hover` details are fetched via
  `racli::definition_details`.
- Outline output kinds are friendly names (`mod`, `trait`, `impl`, `type`,
  `const`, `static`, `field`, `enumMember`, ...) mapped from
  `ast_grep_outline::model::SymbolType`; earlier builds printed raw model
  names (`module`, `interface`, `object`, `typeParameter`, `constant`,
  `variable`).
- Residual classification limitation: `#[cfg(test)]` detection uses the
  tree-sitter AST, so text inside string literals and comments is ignored, but
  a combined predicate such as `#[cfg(all(test, feature = "x"))]` or a test
  helper without any test marker is still not detected.
