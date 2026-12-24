use crate::bench::runner::ARM_ORDER;
use clap::Parser;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavrustCall {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepDef {
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub navrust: Option<NavrustCall>,
}

impl StepDef {
    pub fn validate(&self, where_: &str) -> Result<(), String> {
        match (&self.shell, &self.navrust) {
            (Some(_), None) | (None, Some(_)) => Ok(()),
            _ => Err(format!(
                "{where_}: a step must have exactly one of `shell` or `navrust`"
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskDef {
    pub id: String,
    pub title: String,
    pub question: String,
    #[serde(default)]
    pub expected: Vec<crate::bench::metrics::ExpectedItem>,
    pub arms: BTreeMap<String, Vec<StepDef>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskFile {
    pub workspace_head: String,
    #[serde(default)]
    pub budgets: crate::bench::metrics::BudgetConfig,
    pub tasks: Vec<TaskDef>,
}

pub fn load_task_file(path: &Path) -> Result<TaskFile, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read task file {}: {e}", path.display()))?;
    let file: TaskFile = serde_json::from_str(&text)
        .map_err(|e| format!("cannot parse task file {}: {e}", path.display()))?;
    for task in &file.tasks {
        for arm in ARM_ORDER {
            validate_task_arm(task, arm)?;
        }
    }
    Ok(file)
}

fn validate_task_arm(task: &TaskDef, arm: &str) -> Result<(), String> {
    let steps = task
        .arms
        .get(arm)
        .ok_or_else(|| format!("task '{}' is missing arm '{}'", task.id, arm))?;
    if steps.is_empty() {
        return Err(format!("task '{}' arm '{}' has no steps", task.id, arm));
    }
    for (i, step) in steps.iter().enumerate() {
        step.validate(&format!("task '{}' arm '{}' step {}", task.id, arm, i))?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub workspace_root: PathBuf,
    pub tasks_path: PathBuf,
    pub reports_dir: PathBuf,
    pub navrust_bin: String,
    pub date: Option<String>,
}

#[derive(Parser, Debug)]
#[command(
    name = "navrust-bench",
    version,
    about = "Run the NavRust navigation benchmark"
)]
struct BenchArgs {
    /// Workspace root to benchmark (default: current directory)
    #[arg(long = "root", default_value = ".")]
    workspace_root: PathBuf,
    /// Task definitions JSON file
    #[arg(long = "tasks", default_value = "bench/tasks.json")]
    tasks_path: PathBuf,
    /// Directory where <date>/report.{md,json} are written
    #[arg(long = "reports-dir", default_value = "bench/reports")]
    reports_dir: PathBuf,
    /// Path to the navrust binary
    #[arg(long = "navrust-bin", default_value = "navrust")]
    navrust_bin: String,
    /// Report date folder (YYYY-MM-DD; default UTC today)
    #[arg(long = "date")]
    date: Option<String>,
}

impl From<BenchArgs> for RunOptions {
    fn from(args: BenchArgs) -> Self {
        Self {
            workspace_root: args.workspace_root,
            tasks_path: args.tasks_path,
            reports_dir: args.reports_dir,
            navrust_bin: args.navrust_bin,
            date: args.date,
        }
    }
}

pub fn try_parse_options(args: &[String]) -> Result<RunOptions, clap::Error> {
    BenchArgs::try_parse_from(
        std::iter::once("navrust-bench").chain(args.iter().map(String::as_str)),
    )
    .map(RunOptions::from)
}

pub fn parse_options(args: &[String]) -> Result<RunOptions, String> {
    try_parse_options(args).map_err(|e| e.to_string())
}
