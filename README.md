# NavRust

Token-efficient semantic and structural navigation for AI agents in Rust codebases. NavRust exposes
15 read-only tools through a local daemon and a stdio MCP frontend, returning shaped, budgeted text
instead of raw editor output.

NavRust wraps existing Rust tooling rather than reimplementing it:

- **racli library (`racli = "=0.4.0"`)**: the daemon holds one persistent typed gRPC client
  (`racli::client::Client`, one channel reused across queries) to a supervised `racli server` child
  (cwd = workspace root, spawned with `--symbol-search-limit 10000` instead of the default 1000).
  Symbol resolution uses `racli::symbol::targets`; hover/source formatting uses
  `racli::definition_details` (`definition_details`, `hover_text`, `numbered_source`); location
  rendering uses `racli::text_position` (`display_path`, `position_text`, `SourceLines`).
- **ast-grep libraries (`ast-grep-outline/core/language = "=0.51.4"`)**: `outline` parses Rust
  in-process with `SupportLang::Rust`, compiles the bundled Rust `DEFAULT_OUTLINE_RULES` once
  (`parse_outline_rules` + `CombinedExtractors::try_from_rules`, `--items all` surface), and renders
  from typed `model::OutlineItem`/`OutlineMember` values. No `ast-grep` CLI is used.
- **Daemon plus frontend**: the daemon owns the racli child, logging, caches and budget shaping.
  `navrust mcp` and `navrust call` talk to it over a Unix socket; the MCP frontend never spawns
  rust-analyzer directly.

Every call is stateless: there is no session id, delivery history or stubbing, so repeated identical
calls return fresh content.

## Requirements

- **Rust 1.87+** (`rust-version = "1.87"` in `Cargo.toml`).
- **`protoc`** (Protobuf compiler, e.g. `protobuf-compiler`) at build time: the pinned `racli` build
  script invokes it (on Debian/Ubuntu: `sudo apt-get install -y protobuf-compiler`).
- **`racli` at runtime** on `PATH`, or an explicit binary via `NAVRUST_RACLI_BIN`.
- **`git`** for `diff_context` and `changes_since`.
- A Unix-like platform (the daemon and racli client use Unix domain sockets).

## Build and install

```sh
cargo build --release --locked
cargo install --path . --locked
```

This installs `navrust` (version from `Cargo.toml`, currently `0.1.5`). `navrust --help` prints the
usage summary and exits 0.

## Quick start

```sh
cd /path/to/rust-workspace
navrust init              # optional: write a commented navrust.toml
navrust serve --detach   # or: navrust daemon start
navrust daemon status
navrust call outline '{"path":"src/lib.rs"}'
navrust daemon stop
```

Run in the foreground with `navrust serve`. The socket is
`/tmp/navrust-<first16hex(sha256(canonical_root))>.sock` unless `NAVRUST_SOCKET` is set.
SIGTERM/SIGINT shut down the racli/rust-analyzer child cleanly, remove the socket, and remove the
pidfile only if it still contains this pid. Send foreground output to a persistent log file rather
than a short-lived pipe such as `head`; closed-pipe write errors are ignored, but later log output
would have nowhere to go.

Register the MCP frontend in an MCP client (OpenCode `opencode.jsonc` example):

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

## Commands

| Command | Behavior |
| --- | --- |
| `navrust serve [--detach \| -d]` | Long-lived daemon in the workspace root. `--detach`/`-d` spawns the current executable in a new session with stdin null, appends stdout+stderr to `<state_dir>/daemon.log`, writes `<state_dir>/daemon.pid`, waits up to 15s for the handshake, and prints root/socket/pid/log. `serve --help` exits 0 without starting. |
| `navrust daemon start \| stop \| status` | `start` equals `serve --detach`. `stop` reads the pidfile, verifies `/proc/<pid>/cmdline` looks like navrust, sends SIGTERM via `rustix`, and waits up to 5s. `status` probes the handshake and prints running/not-running plus root/socket/pid/log (exit 0 running, 1 not). |
| `navrust mcp` | Stdio MCP frontend for protocol **2026-07-28** only. Loads `navrust.toml` at startup. On `tools/call` `DAEMON_DOWN` (connect failure only), starts one detached daemon if auto-start is enabled, waits for the handshake, and retries once. `navrust call` never auto-starts. `mcp --help` exits 0 without starting. |
| `navrust call <tool> '<json-args>'` | Debug CLI using the same daemon/core/log/budget path; loads and validates `navrust.toml` at startup. |
| `navrust gain [--since <dur>] [--format json]` | Aggregate JSONL logs: per-tool and total calls, raw/returned chars, saved %, truncations, errors, latency p50/p95. `--since` accepts `30m`, `24h`, `7d`, `1w`, `1h30m`, etc. |
| `navrust init [--force]` | Write the commented default `navrust.toml` at the resolved workspace root, print the path and next-step hint; refuse to overwrite unless `--force`. |

`navrust --version` (and the hidden `version` subcommand) prints the version. Help exits 0; unknown
arguments and other usage errors exit 2.

`serve --detach` / `daemon start` output:

```text
daemon started
root: <workspace root>
socket: <socket path>
pid: <pid>
log: <state_dir>/daemon.log
```

## Configuration (`navrust.toml`)

`navrust.toml` at the workspace root is loaded **once at startup** by `navrust serve`, `navrust
mcp`, `navrust call` and `navrust gain`; restart the daemon and MCP frontend after editing. `navrust
init [--force]` writes the commented template.

### Discovery and precedence

1. `NAVRUST_CONFIG` — exact path. If set but missing, unreadable or invalid, startup fails; there is
   no silent fallback.
2. Otherwise walk from cwd upward, stopping at and including the Cargo workspace root (or
   `NAVRUST_ROOT` when set), and use the first `navrust.toml`. If no Cargo workspace resolves, walk
   upward to the filesystem root.
3. Built-in defaults (identical to the template below).

`NAVRUST_ROOT`, `NAVRUST_SOCKET` and `RACLI_UNIX_SOCKET` (racli library) still take precedence where
they already exist. Validation is strict: unknown keys and invalid values are errors naming the
config path and key, and `version = 1` is required.

### Schema

The canonical template is `templates/navrust.toml`; this block is kept byte-identical by the
`readme_schema_contains_config_template` unit test.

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

- **`[budgets]`**: every tool uses `max_chars` when omitted and clamps explicit values to
  `max_chars_cap`; the hard floor is `MIN_MAX_CHARS = 1000`. Built-ins are 8000 / 32000.
- **`[outline]`**: defaults applied when `outline` omits `depth`, `imports`, `tests` or
  `visibility`; explicit tool arguments override them.
- **`[daemon] auto_start`**: default `true`. `navrust mcp` starts at most one detached daemon
  (serialized across parallel calls) on a `tools/call` `DAEMON_DOWN`, waits for the handshake and
  retries once; `NAVRUST_AUTO_START=0/1` overrides it. `navrust call` never auto-starts.
- **`[grouping] test_globs`**: workspace-relative path globs compiled with `globset`
  (`GlobBuilder`/`GlobMatcher`, forward-slash normalized, case-sensitive, `literal_separator=false`,
  so `*` spans separators and `**` spans directories; `**/tests/**` matches nested paths). Matching
  paths classify as `tests` before `bench`/`src`. Custom lists replace the default list; inline
  `#[cfg(test)]`/test-module range detection still applies. The list must be non-empty and every
  entry a non-empty valid glob.
- **`[tools] disabled`**: entries must be known tool names. Disabled tools are hidden from
  `tools/list`; `tools/call` (and `call`) returns `TOOL_DISABLED` with a hint naming the resolved
  config path.
- **`[logging] dir`**: optional base state directory for `<base>/<root-hash>/<YYYY-MM-DD>.jsonl`.
  The default base is `$XDG_STATE_HOME/navrust` or `~/.local/state/navrust` via `etcetera`; leading
  `~`/`~/` expands to the home directory, relative paths resolve against the workspace root, and
  absolute paths are used as-is.
- **`[logging] retention_days`**: default `30`; `0` keeps logs forever. At daemon startup and date
  rollover in the append path, only files named `YYYY-MM-DD.jsonl` in `<state_dir>/` older than the
  retention window are deleted; `daemon.log`, pidfiles and other files are never touched. Appends
  are serialized and written as one `json\n` buffer to an `O_APPEND` file.

## Environment variables

- `NAVRUST_CONFIG` — exact `navrust.toml` path; missing/invalid is an error, never a fallback.
- `NAVRUST_SOCKET` — daemon socket path (wins over the derived hashed path).
- `NAVRUST_ROOT` — workspace root (wins over `cargo metadata` resolution and bounds config
  discovery).
- `NAVRUST_RACLI_BIN` — explicit `racli` binary path for `racli server`; when unset/empty, `racli`
  is resolved from `PATH` via `which`, then the bare `racli` name.
- `NAVRUST_AUTO_START` — `0`/`1` override for `[daemon] auto_start` in `navrust mcp`.
- `RACLI_UNIX_SOCKET` — honoured by the racli library client when locating the supervised server
  socket (`racli::utils::unix_socket_path_for_dir`).

Workspace root resolution is `NAVRUST_ROOT`, else typed `cargo_metadata`
(`MetadataCommand::no_deps().exec()` → `Metadata.workspace_root`), else canonical cwd on metadata
error. Entry points resolve it once and pass it as a hint to config discovery so `cargo metadata` is
not run twice per process.

Readiness: every racli reply carries `BackendStatus` (`racli::backend_status`, metadata key
`racli-backend`: `Ready`, `Indexing`, `Error(msg)`, `Unknown`). Before each query the daemon polls
`GetVersion` until `Ready` (logging phase transitions to stderr) up to the 120s query deadline; an
`Indexing` reply triggers one re-wait + retry, `Error(msg)` becomes `BACKEND_FAILED`, and deadline
expiry is `INDEXING_TIMEOUT`.

The daemon announces its root in a versioned (`PROTOCOL_VERSION = 1`) NDJSON handshake (`{version,
root}` / `{version, root, ok}`) over the socket. Frontends derive the root the same way and report
`ROOT_MISMATCH` (both roots shown) if the daemon serves another root. Internal messages are
newline-delimited JSON: `DaemonRequest{id,tool,args}` → `DaemonResponse{id,ok,text|error}`.

## MCP protocol (2026-07-28)

`navrust mcp` implements **only** MCP `2026-07-28`
([specification](https://modelcontextprotocol.io/specification/2026-07-28/)). There is no dual-era
compatibility: legacy `initialize`, `notifications/initialized`, `ping`, `logging/setLevel` and
`subscriptions/listen` are not implemented and return JSON-RPC `-32601` when sent as requests.
Roots, Sampling and Logging are not implemented.

Every request must carry `params._meta` with:

- `io.modelcontextprotocol/protocolVersion` — required string; only `"2026-07-28"` is accepted.
- `io.modelcontextprotocol/clientCapabilities` — required JSON object (`{}` is valid).
- `io.modelcontextprotocol/clientInfo` — optional `{name, version}` (both strings when present).

Missing or malformed required fields return JSON-RPC `-32602`. An unsupported version returns
`-32022` (`UnsupportedProtocolVersionError`) with `error.data = {"supported": ["2026-07-28"],
"requested": "<client value>"}`. Every result includes `_meta["io.modelcontextprotocol/serverInfo"]
= {"name": "navrust", "version": "0.1.5"}`.

- **`server/discover`** returns `resultType: "complete"`, `supportedVersions: ["2026-07-28"]`,
  `capabilities: {"tools": {"listChanged": false}}`, `_meta.serverInfo`, `instructions` (from
  `templates/mcp/instructions.md`), `ttlMs: 3600000` and `cacheScope: "public"`.
- **`tools/list`** returns `resultType: "complete"`, the 15 tool definitions in deterministic order
  minus `[tools] disabled` entries (from `templates/mcp/tools.json`), `ttlMs: 3600000`, `cacheScope:
  "public"`, and `_meta.serverInfo`.
- **`tools/call`** returns `resultType: "complete"`, `content`, `isError` and `_meta.serverInfo`.
  Unknown tools and tool errors use `isError: true` with the structured error JSON. Any `_meta`
  inside `arguments` is stripped before the daemon call.

No list-changed notifications are emitted (`tools.listChanged: false`). Notifications (no `id`)
never get a response. Parse errors return `-32700`; unknown methods with an `id` return `-32601`.
Tool calls run concurrently via `tokio::task::spawn_blocking` while responses are written in request
order. Input lines are bounded to 8 MiB (`MAX_MCP_LINE_BYTES`); an oversized line gets `-32600` and
the frontend keeps serving. The embedded instructions file is 510 characters with no trailing
newline.

## Tools

All 15 tools are read-only and return shaped text: metadata lines first (`total: N`, `showing: X of
Y`, `truncated: true/false`, `cursor: <opaque>` when truncated), then extra header lines, group
counts, and items one per line. Every tool's `total`/`showing` counts result items only; headers,
footers, group summaries, `module_tree` root headers, `dependencies` external summaries and
`outline` category summaries are non-counted (and still included in the character budget). Budgets
use `[budgets] max_chars` (built-in 8000), with per-call `max_chars` clamped to `[1000, [budgets]
max_chars_cap]` (built-in 32000); totals are always shown.

Unknown top-level arguments are rejected server-side with `INVALID_ARGS` (e.g. `unknown argument
'path' for text_search`), naming the accepted arguments; target tools also accept top-level `kind`/
`glob`. The MCP schema is mirrored by this server-side allowlist, so a silently ignored argument is
an error.

Cursors are v2: base64url(JSON `{v:2, off, qhash, total, fp}`). `qhash` covers `(tool, normalized
args including filters, excluding max_chars/cursor)`; `fp` is the result-set fingerprint (ordered
`(uri/line/col)` tuples for locations, rendered-line hash for outline, source SHA-256 plus
rendered-line hash for source pages). The backend query is re-run per page; a changed query, total
or fingerprint yields `STALE_CURSOR` with full expected/actual fingerprints and a note that
changing target form, kind, glob or other query arguments changes the query hash. Changing
`max_chars` does not invalidate a cursor. Pages are disjoint and in backend order. Old v1 cursors
are rejected as `INVALID_CURSOR`.

Targets are `{"symbol":"Widget::render"}` XOR
`{"path":"crates/demo/src/lib.rs","line":42,"character":5}` (1-based API). For a symbol target, more
than one distinct definition yields `AMBIGUOUS` (up to 10 candidates `name [kind] path:line`, hint
to add `kind`/`glob` or use a position); zero yields `NOT_FOUND`. Qualified symbol names
(`Type::member` or `a::b::Type::member`) require the resolved definition's immediate container to
match the qualifier's last segment (generic arguments like `ComponentRegistration<T>` are stripped).
If the first attempt has no matching container, NavRust resolves the leaf name once and retries the
qualifier filter; otherwise `NOT_FOUND` lists the rejected candidates. Re-export (`use` / `pub use`)
sites are excluded from symbol-target definitions, including multi-line use trees.

Position targets are validated before the backend call (missing file, directory and out-of-workspace
paths return `INVALID_TARGET`; trailing-newline phantom lines are not counted, and character bounds
use UTF-16 code units with end-of-line allowed). A valid position is canonicalized through
`find_definition`, then `document_symbols` to synthesize a symbol-labelled target so downstream
tools filter declarations and compute type-like behavior consistently; if no symbol is found the raw
position is kept. `kind`/`glob` may sit beside `target` or inside it (top-level wins); for position
targets they are accepted but do not filter.

On semantic tools (`definition`, `references`, `symbol_source`, `callers`, `callees`,
`implementations`, `context`, `impact`), `kind`/`glob` filter the **resolved symbol definition**
(name resolution only), not the returned sites. Kind filters are validated and applied by NavRust
(racli receives no kind): unknown kind → `INVALID_ARGS` listing accepted kinds; type aliases reported
by rust-analyzer as `TYPE_PARAMETER` are normalized to `TYPE_ALIAS` when the source line is a `type`
declaration; `type`, `type_alias` and `type_parameter` match aliases (and genuine type parameters);
`method` matches `METHOD` and container-qualified `FUNCTION` (associated functions); `macro` matches
`macro_rules!` definitions, which are labelled `[MACRO]`. Aliases include `trait`/`interface`,
`const`/`constant`, `static`/`variable`, `module`/`mod`, `enum_member`/`variant`, etc.

1. **`outline(path, depth?, imports?, tests?, visibility?, kind?, pattern?, max_chars?, cursor?)`**
   — ast-grep-outline in-process. Missing files remain `NOT_FOUND`; a directory returns `INVALID_ARGS`;
   an existing file whose items are empty after filters returns a shaped empty success (`total: 0`)
   with a note (`all outline items are in test code; pass tests:true to include them` or `no outline
   items found (outline supports Rust source files)`). If source contains `macro_rules!`, a
   non-counted note warns that macro-generated items may be omitted.
   - `depth` `1|2|3`, default `2`: `1` = top-level types/modules plus grouped summaries (impls
     grouped by self type with member counts, e.g. `L10-20 struct Widget · impl Widget: 3 methods`;
     remaining categories summarized with counts/ranges; imports summarized only); `2` = plus member
     names (no signatures); `3` = plus signatures (` Parent.member L<start>-<end> <kind>:
     <signature>`).
   - `imports` default `false`: include `use` items. `tests` default `false`: include test
     modules/items and test files via the classifier/ranges. `visibility` `all|public|private`,
     default `all`: `public` keeps top-level items/members with `pub` (impl blocks stay as
     containers), `private` is the inverse; filters apply at every depth and containers are kept
     when themselves or a retained member matches.
   - `kind` (CSV of `struct, enum, trait, impl, function, method, type, const, static, mod, field,
     enumMember`; aliases `interface`, `object`, `constant`, `typeParameter`, `variable`, `module`
     accepted) and `pattern` (regex over item/member names) both apply to items and members. When a
     container itself matches `kind` or `pattern`, all of its members are kept (so `kind:
     "enum,impl"` still lists the enum's `enumMember` members); otherwise only matching members are
     kept. Output kind names are friendly names (`mod`, `trait`, `impl`, `type`, `const`, `static`,
     `field`, `enumMember`, ...), mapped from `ast_grep_outline::model::SymbolType`. Ranges are
     always `L<start>-<end>`.
2. **`symbol_search(query, kind?, glob?, scope?, max_chars?, cursor?)`** — workspace symbol search
   across all symbol kinds (`searchKind=allSymbols`); `scope` is `"workspace"` (default) or
   `"workspace-and-dependencies"` (runs BOTH workspace and dependency searches and merges them,
   workspace results first). Exact-name matches rank first (case-sensitive exact, then
   case-insensitive exact, then case-insensitive prefix), preserving rust-analyzer order within each
   tier. Qualified queries `Type::member` / `a::b::Type::member` search the leaf name and keep only
   exact leaf-name matches whose `container_name` last segment (generic arguments stripped) matches
   the qualifier; unqualified queries do not filter by container. Re-export sites are excluded.
   Optional `kind` is a comma-separated case-insensitive result filter (`function`/`fn`, `method`
   [includes container-qualified `FUNCTION`], `struct`, `enum`, `enum_member`/`variant`,
   `trait`/`interface`, `const`/`constant`, `static`/`variable`, `module`/`mod`, `type`,
   `type_parameter`, `field`, ..., `macro`); optional `glob` filters workspace-relative paths
   (invalid glob → `INVALID_ARGS`). One line per symbol: `name [KIND] path:line:col`; duplicates
   removed and cursor-paginated.
3. **`definition(target, hover=true, source=false, kind?, glob?, max_chars?, cursor?)`** — resolved
   definitions (`find_definition`). Symbol targets resolve through re-exports to the underlying
   definition; the re-export site is not reported separately. `hover` extracts signature text from
   hover markdown, dropping bare module/type-path labels and duplicate lines while preserving the
   no-fence fallback; `source=true` shows the complete numbered source instead, one output line per
   item, paginated losslessly (oversized single lines emitted whole; source SHA-256 in the
   fingerprint). `total` counts numbered source lines only; the location header is a separate header
   line. If a resolved definition has no source (e.g. macro-generated), both `definition source=true`
   and `symbol_source` return the same shaped `total: 0` result with a non-counted note instead of
   one failing with `NOT_FOUND`.
4. **`references(target, kind?, glob?, max_chars?, cursor?)`** — `find_references` at the resolved
   definition. Deduplicated by `(uri,start,end)` before counting/grouping/pagination; the
   declaration is excluded from items and `total` and shown as a separate `definition: path:line:col
   Name [KIND]` header. Grouped `src`/`tests`/`bench`/`other` with counts first, then
   `path:line:col: <source line>`. Test classification covers a `tests`/`test` path segment,
   `tests.rs`/`test_*.rs`/`*_test.rs`/`*_tests.rs` basenames, or lines in `tests`/`test_*`/`*_tests`
   modules or `#[cfg(test)]` items (cached by file content hash). For `TYPE_ALIAS` targets, synthetic
   `Self` lines from unrelated generic impls are dropped; re-export (`use`/`pub use`) lines may still
   appear among references (they are excluded only from symbolic definitions and `symbol_search`).
5. **`symbol_source(target, kind?, glob?, max_chars?, cursor?)`** — complete item source via the
   same source path and line pagination as `definition source=true` (same line stream and cursor
   fingerprint, including the no-source note for macro-generated definitions). `total` counts
   numbered source lines only; the location header is a separate header line and is not counted.
6. **`callers(target, depth=1, kind?, glob?, max_chars?, cursor?)`** — inbound call hierarchy via
   `Client::prepare_call_hierarchy` + `Client::incoming_calls`; `depth` clamped to `[1,3]`.
   Deduplicated by caller location; target excluded; self-calls shown as `recursive: true (N
   self-call sites)`; root is a `center:` header line (the resolved target kind is used for macros/
   aliases). Groups `production:`/`tests:` (plus `external:` for non-workspace paths); lines are
   `name path:line:col`. If no call-hierarchy item exists for a type-like resolved target, `NOT_FOUND`
   names `references` and `implementations` in its hint.
7. **`callees(target, depth=1, kind?, glob?, max_chars?, cursor?)`** — outbound call hierarchy via
   `Client::outgoing_calls`; same clamp/dedup/headers. Workspace callees are `production:`/`tests:`;
   non-workspace std/dependency paths go to a separate `external:` group.
8. **`implementations(target, kind?, glob?, max_chars?, cursor?)`** — typed
   `Client::find_implementations`. Ambiguous names (e.g. trait `Renderer` vs
   `WidgetError::Renderer`) return `AMBIGUOUS` unless `kind`/`glob` narrows them. Grouped
   `src`/`tests`/`bench`/`other` with counts first; each item shows the impl location plus `impl
   Trait for Type` source. Test-scope ranges classify impls inside tests as `tests`. Derive
   attribute rows and macro-invocation argument rows that are not actual impl declarations are
   filtered; local types declared inside function bodies remain a documented rust-analyzer limitation.
9. **`context(target, include?, max_chars?)`** — composite one-call context. `include` is a subset
   of `signature, documentation, source, callers, callees, references, implementations, tests`
   (default `["signature","documentation","callers","tests"]`), always rendered in canonical order.
   `callers` = production callers; `tests` = test callers grouped by file with test function names;
   `references` = group counts only; `source` = bounded excerpt; `implementations` = counts + first
   few. **Not cursor-paged**: continuations go through specialized tools. Budget policy prioritizes
   metadata, definition header and `signature`, then water-fills the rest (largest section loses its
   last line first) with hard caps: documentation 6 lines, source 12, callees 20, implementations 5.
   `truncated: true` and `continuation:` entries appear only for sections actually clipped
   (`shown < available`); references are counts-only by design and never emit a continuation, and
   zero-item or fully shown implementations do not either. For type-like targets, empty callers/
   tests/callees summaries state that call hierarchy tracks function calls only and point to
   references/implementations.
10. **`impact(target, depth=1, kind?, glob?, max_chars?, cursor?)`** — affected-callers view.
    `depth` is strictly `1` or `2` (other values → `INVALID_ARGS`). Header reports
    `production_callers`, `test_coverage`, `direct_files_affected`; depth 2 adds bounded
    `first_caller <- its callers` second-order lines (capped at 20 with a continuation note).
    Type/trait targets also report implementations and reference counts by group. Direct files
    combine production callers, test callers and implementation files. Cursor-paginated.
11. **`module_tree(crate? | path?, depth=2, max_chars?, cursor?)`** — nested module
    tree/responsibilities. Provide exactly one of `crate` or `path`; omit both for a workspace
    summary (one line per crate with src path + file/line counts, sorted by crate name). `depth`
    default 2, clamped `[1,6]`. Walks `.rs` files skipping `target/`, summarizes each file with
    `lines=N` and top-level symbols/impl method counts via the in-process outline (cap 40 symbol
    tokens with `+K more`), marks test files/modules `[tests]`, and handles `mod.rs` plus submodule
    directories. The root `crate`/`path` line is a non-counted header, and a `macro_rules!` warning
    note is added when relevant. Cursor-paginated.
12. **`dependencies(crate?, reverse=false, depth=1, max_chars?, cursor?)`** — workspace crate
    dependencies from `cargo_metadata`'s typed `Resolve` graph (never parses `cargo tree` text).
    Omit `crate` for a workspace summary. Forward edges are `dependent -> dependency`;
    `reverse=true` walks dependents. `depth` default 1, clamped `[1,4]`. Workspace-internal edges
    are sorted; for a crate query, a non-counted header line lists distinct external crate names
    (`external: N (a, b, ...)`), while workspace summary lines keep per-crate counts. Only edge
    lines are counted in `total`/cursor pages. Cursor-paginated.
13. **`diff_context(base=HEAD, paths?, max_chars?, cursor?)`** — changed symbols and affected
    callers. Runs `git diff -U0 <base> -- '*.rs'` in the workspace root, maps hunks to the most
    specific enclosing outline symbol (method beats impl, field beats struct), and reports
    `path:start-end Name [KIND]` with production/test caller counts and up to 5 listed callers.
    Unmapped hunks are `path:start-end <unmapped> [NONE]` (changed lines outside any outline
    symbol; a `note:` header explains this when present); caller resolution failures are inline.
    Untracked `.rs` files are `[untracked]`; empty diffs report `no changes`; non-git repos return a
    structured error. Results are cached per root/base/path filters/git-state signature (HEAD, diff and
    untracked content hash; 60s TTL, bounded) so cursor pages and `changes_since` reuse them without
    stale results. Cursor-paginated.
14. **`text_search(query, fixed_string=false, case=smart, glob?, max_chars?, cursor?)`** —
    in-process grep-searcher/grep-regex/ignore/globset search. Honours `.gitignore`, skips hidden
    files, `.git/` and `target/`; `glob` filters workspace-relative paths (e.g. `crates/demo/**`,
    `*.md`). `case` is `smart` (default: case-insensitive unless the query has an uppercase
    literal), `sensitive` or `insensitive`; `fixed_string` makes the query literal. Output: `total:
    N matches in M files`, `showing: X of N`, `truncated`, optional `cursor`, group counts
    (`src`/`tests`/`bench`/`other` via the classifier including inline test ranges), then items
    grouped by group and file with per-file counts; each match is `path:line:col: <line text>` (line
    text trimmed and capped at 200 chars, marked `[trimmed]`). Empty results print `0 matches`.
    `raw_chars` is the sum over all matching lines of each line's character count excluding its
    terminator, measured before trimming/capping/budget slicing.
15. **`changes_since(base=HEAD, paths?, max_chars?, cursor?)`** — changed symbols since a git
    revision (default `HEAD`, same as `diff_context`), reusing its hunk→symbol mapping, grouped by
    file with production/test caller counts; optional comma-separated `paths` prefix filter. Unmapped
    hunks use the same `<unmapped> [NONE]` form and `note:` header as `diff_context`. Empty diff
    reports `no changes since <base>`. Cursor-paginated.

Diagnostics is not a tool: pinned racli 0.4.0 exposes `get_version`, `search`,
`search_with_options`, `find_definition`, `find_implementations`, `find_references`, `rename`,
`prepare_call_hierarchy`, `document_symbols`, `incoming_calls`, `outgoing_calls` and `hover`, but no
diagnostics RPC; obtaining diagnostics would require a full `cargo check`/`clippy` in the query
path.

## Logging and `raw_chars`

The daemon appends one JSONL record per query (success or error) to `<[logging] dir or
$XDG_STATE_HOME/navrust or ~/.local/state/navrust>/<root-hash>/<YYYY-MM-DD>.jsonl` (daemon-local
date). Success records: `ts`, `tool`, `target` (symbol name, query or `path:line`; never code
bodies), `raw_chars`, `returned_chars`, `truncated`, `latency_ms`, `error_code` (`null`). Error
records use `returned_chars: 0`, `truncated: false`, and the error code. Detached daemons keep
output in `daemon.log` and pid in `daemon.pid` under the same `<root-hash>/`.

NavRust daemon and MCP event lines are UTC-timestamped as
`YYYY-MM-DDTHH:MM:SS.ffffffZ [navrust] ...` (`[navrust mcp] ...` in the MCP frontend); one-shot CLI
output and errors remain plain and un-timestamped. Forwarded `racli` stderr lines are prefixed
`[racli] ` and keep racli's own timestamps. The benign `WARN notify error: No path was found.` line
is filtered out; ANSI color escapes are stripped when stderr is not a TTY (for example `daemon.log`)
and kept when stderr is a terminal.

`raw_chars` is uniformly the length of the rendered pre-budget text (all item lines before
pagination/shaping); for `text_search` it is the sum of matched line lengths described above; on
backend failure it is 0.

Daemon-global caches: `test_ranges_cache` stores test-scope line ranges per workspace path validated
by file SHA-256 (re-parsed only when content changes), `outline_spans_cache` stores outline spans
per `(path, file SHA-256)` (bounded to 4096 entries), and the bounded `diff_context`/`changes_since`
cache is keyed by canonical root, base, path filters and current Git state signature (60s TTL).
RA responses are not cached across differing code states.

`navrust gain` reads the configured log directory and reports in text and JSON (`--format json`),
per tool and in `total`: `calls`, `raw_chars`, `returned_chars`, `saved_pct`, `truncations`,
`errors`, `latency_p50_ms`, `latency_p95_ms`. `--since` filters records by time; text output ends
with a `totals:` block.

## Error codes

Error shape everywhere: `{"error": {"code", "message", "hint"}}` (MCP tool error content as JSON
text; daemon protocol as a typed field; `call` prints it to stderr and exits 1).

| Code | Meaning |
| --- | --- |
| `AMBIGUOUS` | Symbol resolved to more than one distinct definition; candidates listed. |
| `NOT_FOUND` | No definition, references or outline items found. |
| `INVALID_TARGET` | `target` is not exactly one of the symbol/position forms, or a position is out of range. |
| `INVALID_ARGS` | Other argument problems (bad `scope`, `max_chars`, unknown tool, etc.). |
| `TOOL_DISABLED` | Tool is in `[tools] disabled`; hidden from `tools/list` and rejected on `tools/call`/`call`. |
| `INVALID_CURSOR` | Cursor undecodable, wrong version, or offset out of range. |
| `STALE_CURSOR` | Cursor was for a different query, or the re-run total/result fingerprint changed (expected vs actual shown; fingerprint prefix included). |
| `DAEMON_DOWN` | Frontend/`call` cannot reach the daemon (connect failure); hint names `navrust serve` in the workspace root. |
| `DAEMON_NO_RESPONSE` | Daemon accepted the connection but closed it without a response (handshake/request write or read failure, EOF, empty reply); hint points to daemon log/stderr and `navrust serve`. |
| `ROOT_MISMATCH` | Daemon serves a different workspace root than this process resolved (both shown). |
| `BACKEND_FAILED` | racli failed (after one supervised-server restart for transport failures), outline extraction failed, or RA reported `BackendStatus::Error`. |
| `INDEXING_TIMEOUT` | Backend not ready or query exceeded the 120s deadline; retryable. |
| `PROTOCOL_ERROR` | Daemon handshake/protocol mismatch; restart `navrust serve`. |

## Benchmark suite

`bench/` contains a reproducible navigation benchmark. Run it against any Rust workspace:

```sh
bench/run --root /path/to/workspace
```

The runner (`src/bench/runner/`, binary `src/bin/navrust-bench.rs`) starts a fresh `navrust serve`
daemon in the target workspace, runs each task across `shell`, `navrust_tools` and `navrust_context`
arms, scores expected items by substring matching, evaluates data-driven budgets from
`bench/tasks.json`, writes `bench/reports/<date>/report.md` + `report.json`, stops the daemon with
SIGTERM, and exits non-zero on any budget failure. The target is queried read-only; the runner fails
clearly if workspace HEAD differs from `workspace_head` in `bench/tasks.json`. The committed
`bench/tasks.json` is a small synthetic example using a fictional `crates/demo` crate and is
validated by `tests/bench_metrics.rs`. Metric definitions are in `bench/README.md` and
implemented/tested in `src/bench/metrics.rs`; `/bench/reports/` is ignored by git.

## Module layout

- `src/core/{mod,args,classify,cursor,error,page,path,process,target}.rs` — domain errors, hashing,
  cursor v2/shaping, target/classification helpers and unit tests.
- `src/config.rs` — `navrust.toml` schema/defaults/validation, discovery precedence, XDG state dir,
  `init` template and disabled-tool error.
- `src/daemon/{mod,protocol,log,client,server,lifecycle}.rs` — daemon, client protocol, JSONL
  logging/retention, detached lifecycle and pidfile/handshake helpers.
- `src/mcp/{mod,schemas,protocol,stdio}.rs` — MCP 2026-07-28 frontend (`schemas.rs` loads
  `templates/mcp/tools.json`; protocol/stdio implement discovery, tools, `_meta`, concurrency,
  bounded lines and auto-start).
- `src/gain.rs` — JSONL aggregation and gain metrics. `src/output.rs` — stdout/stderr helpers that
  ignore closed-pipe writes. `src/text_search.rs` — in-process text search.
- `src/core/kind.rs` — shared kind tokens, validation and source-aware matching; `src/backend/
  tool_args.rs` — authoritative per-tool top-level argument allowlists.
- `src/backend/{mod,state,supervisor}.rs` — backend state, racli child/client supervision,
  `execute_tool` and shared tool outcome; `src/backend/source_scan.rs` — re-export/source-line
  detection; `src/backend/impl_filter.rs` — derive/macro-argument/`Self` row filtering.
- `src/backend/outline/{mod,extract,render}.rs`,
  `src/backend/navigation/{mod,search,definition,references,call_hierarchy,implementations,hover}.rs`,
  `src/backend/diff/{mod,git,entries,tool}.rs`, `src/backend/resolve.rs` with
  `src/backend/resolve/{targets,position}.rs`, plus
  `{semantic,context,impact,module_tree,dependencies,changes_since}.rs` — target
  resolution/classification, outline, navigation, shared semantic collectors, context, impact,
  module tree, dependencies, diff context and changes_since.
- `src/bench/runner/{mod,options,exec,report}.rs` + `src/bench/{mod,metrics}.rs` +
  `src/bin/navrust-bench.rs` — benchmark metrics, options, daemon orchestration and reporting.
- `templates/navrust.toml` — canonical config template included by `src/config.rs` and mirrored
  verbatim above. `templates/usage.txt` — CLI usage/help included by `src/main.rs` with `{version}`
  substituted at runtime. `templates/mcp/{instructions.md,tools.json}` — MCP instructions and 15
  tool schemas included by `src/mcp/`.

## Development and testing

```sh
cargo fmt --check
cargo clippy --all-targets --offline -- -D warnings
cargo test --locked
cargo install --path . --locked
```

`cargo test --locked` currently runs **197 tests**: 93 library unit, 5 main-binary unit, 99
integration and 0 doc tests. Install `protoc` before building (see [Requirements](#requirements)).

## Limitations and non-goals

- Diagnostics is deferred: pinned racli has no diagnostics RPC, and getting diagnostics would
  require a full `cargo check`/`clippy` in the query path.
- Not implemented: module-deps/expand/deps tools, multi-root daemon, crates.io publishing,
  shell-command compression, and benchmark behavior beyond the navigation harness.
- Classification limitation: `#[cfg(test)]` detection uses the tree-sitter AST (so strings/comments
  are ignored), but combined predicates like `#[cfg(all(test, feature = "x"))]` or inline test
  functions without `#[cfg(test)]` are not detected.
- `implementations` does not report impls of local types declared inside function bodies
  (rust-analyzer limitation).
- `outline` `total` depends on `depth`: depth `1` folds impls into summaries such as `impl Widget:
  146 methods`, while depth `2` lists impl blocks and members; matching containers keep all their
  members.
- `symbol_search` searches all symbol kinds with exact-name-first ranking; optional `kind` filters
  the returned results and `glob` filters workspace-relative paths. `workspace-and-dependencies`
  runs both searches and merges them (workspace results first).
- Qualified symbol names require the resolved definition's immediate container (generic arguments
  stripped) to match the qualifier's last segment; a mismatch after the leaf-name retry returns
  `NOT_FOUND` listing the rejected candidates.
- `implementations` filters `#[derive...]` rows and macro-argument rows, but still cannot report
  impls of local types declared inside function bodies (rust-analyzer limitation).
- Position targets are canonicalized through `find_definition`/`document_symbols`; positions
  outside the workspace, missing paths, directories and out-of-range lines/columns return
  `INVALID_TARGET`. `outline` returns a shaped empty success with an explanatory note for existing
  files with no items after filters; missing files remain `NOT_FOUND` and directories remain
  `INVALID_ARGS`.
- `context` sets `truncated: true` and emits `continuation:` only for sections with `shown <
  available`; references are counts-only by design. For type-like targets, empty call-hierarchy
  sections note that call hierarchy tracks function calls only and point to
  references/implementations.
- MCP support is intentionally limited to protocol `2026-07-28`; there is no legacy
  `initialize`/`ping` compatibility layer.

## License

Apache-2.0. See [LICENSE](LICENSE).
