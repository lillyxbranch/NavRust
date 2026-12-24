# NavRust navigation benchmark

This suite is a reproducible regression budget for the claim that NavRust
reduces retrieved context by 60–80% while losing none of the required answers
when navigating a Rust workspace. It runs **read-only** commands against the
target workspace (never writes or edits it).

The committed `bench/tasks.json` is a small synthetic example using a
fictional `crates/demo` crate so the task format is documented and validated.
Replace the example tasks with questions about your own target workspace.

## Run

From the repository root:

```sh
bench/run --root /path/to/workspace
```

This builds/runs the `navrust-bench` binary and prints a table. It exits
non-zero when any regression budget fails. The runner invokes the installed
NavRust binary for real tool calls; install it first if needed:

```sh
cargo install --path . --locked --bin navrust
```

Optional flags:

- `--root <dir>` (default `.` — path to the target Rust workspace)
- `--tasks <file>` (default `bench/tasks.json`)
- `--reports-dir <dir>` (default `bench/reports`)
- `--navrust-bin <path>` (default `navrust`, resolved on `PATH`)
- `--date <YYYY-MM-DD>` (default UTC date; selects the report folder)

Artifacts are written to `bench/reports/<date>/report.md`,
`bench/reports/<date>/report.json` and `daemon.log` in the same folder.
`/bench/reports/` is ignored by git.

The runner refuses to start if a daemon is already serving the workspace; stop
it first. It starts one fresh `navrust serve` daemon in the target workspace
root, executes every task/arm, stops the daemon with SIGTERM, waits for it to
exit and for the socket to disappear, and records cleanup in the report.

## Task file schema

`bench/tasks.json` is a JSON object with:

- `workspace_head` — the git commit SHA of the target workspace the expected
  answer items were verified against. The runner fails clearly if the target
  workspace HEAD differs.
- `budgets` — optional global `defaults` plus per-task overrides under
  `tasks.<task-id>` (see **Budgets** below).
- `tasks` — a non-empty list of task objects:
  - `id` — unique task identifier.
  - `title` — short human-readable title.
  - `question` — the question an agent would ask.
  - `expected` — answer items checked against each arm's output:
    - `label` — human-readable item name reported when missing.
    - `needle` — verbatim substring to find in stdout+stderr.
    - `alternatives` — optional list of additional substrings that also count
      as a match.
  - `arms` — an object with exactly the three required keys `shell`,
    `navrust_tools` and `navrust_context`; each maps to a non-empty list of
    steps:
    - `{"shell": "<command>"}` runs the command with `/bin/sh -c` in the
      workspace root.
    - `{"navrust": {"tool": "<name>", "args": {...}}}` runs `navrust call` with
      the given tool and JSON arguments (the `args` value is optional,
      defaulting to `{}`).
    - A step must contain exactly one of `shell` or `navrust`.

Example task:

```json
{
  "id": "demo-add-symbol",
  "title": "Locate the demo add function",
  "question": "Where is `add` defined?",
  "expected": [
    {"label": "definition location", "needle": "crates/demo/src/lib.rs:2"},
    {"label": "smoke output", "needle": "demo-ok"}
  ],
  "arms": {
    "shell": [
      {"shell": "printf 'demo-ok\\n'"},
      {"shell": "grep -Hn 'pub fn add' crates/demo/src/lib.rs"}
    ],
    "navrust_tools": [
      {"navrust": {"tool": "definition", "args": {"target": {"symbol": "add"}}}}
    ],
    "navrust_context": [
      {"navrust": {"tool": "context", "args": {"target": {"symbol": "add"}, "include": ["signature"]}}}
    ]
  }
}
```

## Stateless calls

Every `navrust call` is independent: there is no session id, delivery history
or stubbing, so each step returns full budgeted content. The runner removes
`NAVRUST_SOCKET` from child environments so the derived daemon socket is used.

## Metrics

Per task and arm (see `src/bench/metrics.rs`):

- `calls` — number of executed steps.
- `retrieved_chars` — sum over steps of `stdout` + `stderr` character counts
  (exactly what an agent would see).
- `estimated_tokens` — `retrieved_chars / 4`.
- `total_latency_ms` — sum of wall-clock latency per step.
- `duplicate_chars` — characters of normalized lines that repeat after their
  first occurrence in the arm's concatenated output. Normalization collapses
  whitespace runs to one space and trims; empty lines are ignored.
- `missing_expected` / `missing_items` — expected answer items not found.
- `replay_weighted_tokens` — `sum(step_chars/4 × (1 + number of later steps))`,
  weighting earlier output more heavily because it stays in the model's context
  for the remaining steps.
- `max_warm_latency_ms` — maximum latency of non-cold steps.
- `chars_ratio_vs_shell` — `arm.retrieved_chars / shell.retrieved_chars`.
- `budget_pass` — whether all configured budgets for that arm pass.

Expected answer items are checked by verbatim substring match against the
concatenated stdout+stderr of all steps in that arm. An item matches when its
`needle` or one of its `alternatives` appears. Each task file records the
target workspace commit SHA the expected items were verified against
(`workspace_head`); the runner fails clearly if the target workspace HEAD has
changed. The harness never fabricates an answer by parsing the shell output:
expected needles are derived from the target workspace at the recorded HEAD.

## Budgets

Budgets live in `bench/tasks.json` under `budgets.defaults`, with optional
per-task overrides under `budgets.tasks.<task-id>`:

```json
"budgets": {
  "defaults": {
    "require_zero_missing_arms": ["shell", "navrust_tools", "navrust_context"],
    "max_chars_ratio_vs_shell": {"navrust_context": 0.4, "navrust_tools": 0.65},
    "max_warm_latency_ms": 1000,
    "max_warm_latency_arms": ["navrust_tools", "navrust_context"]
  },
  "tasks": {}
}
```

- `require_zero_missing_arms`: these arms must find all expected items.
- `max_chars_ratio_vs_shell`: per-arm maximum retrieval ratio versus the shell
  arm. Target is ≥60% reduction (`navrust_context <= 0.4`). If a task's shell
  workflow is inherently small, give that task an override with an explicit
  ratio and explain it in the override or task notes rather than changing the
  global target silently.
- `max_warm_latency_ms` / `max_warm_latency_arms`: every non-cold step in the
  listed arms must be below the limit. The first NavRust step after daemon start
  is marked `cold` (language-server warm-up) and exempt.
- A non-zero step exit code is always a budget failure.

All budget logic is data-driven in `src/bench/metrics.rs::evaluate_arm_budget`;
there are no hard-coded pass rules in the runner.

## Adding a task

Add an object under `tasks` in `bench/tasks.json`, then:

1. Inspect the target workspace read-only and derive exact expected items
   (paths and lines, symbol names, counts, test files/functions).
2. Update `workspace_head` to
   `git -C /path/to/workspace rev-parse HEAD`.
3. Run `bench/run --root /path/to/workspace`; inspect missing labels and raw
   commands in `report.md`.
4. Add/adjust budgets only as data in `budgets`, and re-run.

The committed example is validated by `tests/bench_metrics.rs`
(`committed_example_tasks_load`).

## Out of scope

The benchmark suite covers navigation only; shell-command compression and any
NavRust changes beyond the benchmark harness are not part of this package.
