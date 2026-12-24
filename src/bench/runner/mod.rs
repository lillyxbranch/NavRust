//! Navigation benchmark runner.
//!
//! Loads `bench/tasks.json`, starts a fresh `navrust serve` daemon in the
//! target workspace (read-only), executes each task's three arms, scores
//! expected answer items, evaluates data-driven regression budgets and writes
//! `bench/reports/<date>/report.md` + `report.json`.

mod exec;
mod options;
mod report;

pub const ARM_ORDER: [&str; 3] = ["shell", "navrust_tools", "navrust_context"];

pub use exec::run_benchmark;
pub use options::{
    load_task_file, parse_options, try_parse_options, NavrustCall, RunOptions, StepDef, TaskDef,
    TaskFile,
};
pub use report::{ArmReport, CleanupReport, Report, StepReport, SummaryReport, TaskReport};
