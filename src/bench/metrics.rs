//! Pure benchmark metrics and budget evaluation for the benchmark suite.
//! No daemon or filesystem access here; every function is deterministic and
//! unit-tested with synthetic step outputs.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Shell,
    Navrust,
}

impl StepKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            StepKind::Shell => "shell",
            StepKind::Navrust => "navrust",
        }
    }
}

/// Captured result of one benchmark step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepResult {
    pub index: usize,
    pub kind: StepKind,
    /// Exact shell command or `navrust call <tool> '<json>'` string.
    pub command: String,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub latency_ms: u64,
    /// True for the first navrust step of the whole benchmark run (cold RA).
    pub cold: bool,
}

impl StepResult {
    pub fn stdout_chars(&self) -> usize {
        self.stdout.chars().count()
    }
    pub fn stderr_chars(&self) -> usize {
        self.stderr.chars().count()
    }
    /// Exactly what an agent would see: stdout followed by stderr, chars.
    pub fn returned_chars(&self) -> usize {
        self.stdout_chars() + self.stderr_chars()
    }
    pub fn combined_output(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
    pub fn estimated_tokens(&self) -> f64 {
        self.returned_chars() as f64 / 4.0
    }
}

/// One ground-truth answer item. It is found when `needle` or any
/// `alternatives` entry is a verbatim substring of the concatenated arm
/// output (stdout+stderr across steps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedItem {
    pub label: String,
    pub needle: String,
    #[serde(default)]
    pub alternatives: Vec<String>,
}

impl ExpectedItem {
    pub fn matches(&self, haystack: &str) -> bool {
        haystack.contains(&self.needle)
            || self.alternatives.iter().any(|alt| haystack.contains(alt))
    }
}

/// Computed metrics for one task/arm.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmMetrics {
    pub calls: usize,
    pub retrieved_chars: usize,
    pub estimated_tokens: f64,
    pub total_latency_ms: u64,
    pub duplicate_chars: usize,
    pub missing_expected: usize,
    pub missing_items: Vec<String>,
    pub replay_weighted_tokens: f64,
    /// Max latency of all non-cold steps (0 when none).
    pub max_warm_latency_ms: u64,
}

/// Collapse every whitespace run to one space and trim; used for the
/// duplicate-line metric.
pub fn normalize_whitespace(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Chars of normalized lines that repeat after their first occurrence in the
/// concatenated arm output. Empty lines are ignored.
pub fn duplicate_chars(steps: &[StepResult]) -> usize {
    let mut seen: HashSet<String> = HashSet::new();
    let mut dup = 0usize;
    for step in steps {
        let combined = step.combined_output();
        for line in combined.lines() {
            let norm = normalize_whitespace(line);
            if norm.is_empty() {
                continue;
            }
            if !seen.insert(norm.clone()) {
                dup += norm.chars().count();
            }
        }
    }
    dup
}

/// Replay-weighted estimated tokens: for each step, `chars/4` weighted by
/// `1 + number of subsequent steps` (earlier output stays in context).
pub fn replay_weighted_tokens(steps: &[StepResult]) -> f64 {
    let n = steps.len();
    let mut total = 0.0;
    for (i, step) in steps.iter().enumerate() {
        total += step.estimated_tokens() * (n - i) as f64;
    }
    total
}

/// Compute every metric required by the benchmark for one arm.
pub fn compute_arm_metrics(steps: &[StepResult], expected: &[ExpectedItem]) -> ArmMetrics {
    let calls = steps.len();
    let retrieved_chars: usize = steps.iter().map(StepResult::returned_chars).sum();
    let estimated_tokens = retrieved_chars as f64 / 4.0;
    let total_latency_ms: u64 = steps.iter().map(|s| s.latency_ms).sum();
    let duplicate_chars = duplicate_chars(steps);

    let concatenated: String = steps.iter().map(StepResult::combined_output).collect();
    let mut missing_items = Vec::new();
    for item in expected {
        if !item.matches(&concatenated) {
            missing_items.push(item.label.clone());
        }
    }

    let max_warm_latency_ms = steps
        .iter()
        .filter(|s| !s.cold)
        .map(|s| s.latency_ms)
        .max()
        .unwrap_or(0);

    ArmMetrics {
        calls,
        retrieved_chars,
        estimated_tokens,
        total_latency_ms,
        duplicate_chars,
        missing_expected: missing_items.len(),
        missing_items,
        replay_weighted_tokens: replay_weighted_tokens(steps),
        max_warm_latency_ms,
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Data-driven regression budgets. Defaults are merged with a per-task
/// override when one exists in `bench/tasks.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetSpec {
    /// Arms that must have zero missing expected items.
    #[serde(default)]
    pub require_zero_missing_arms: Vec<String>,
    /// Arm -> maximum `retrieved_chars / shell.retrieved_chars` ratio.
    #[serde(default)]
    pub max_chars_ratio_vs_shell: BTreeMap<String, f64>,
    /// Maximum warm latency (ms) per step (cold steps exempt).
    #[serde(default)]
    pub max_warm_latency_ms: Option<u64>,
    /// Arms the latency limit applies to; empty means all arms.
    #[serde(default)]
    pub max_warm_latency_arms: Vec<String>,
}

impl BudgetSpec {
    /// Overlay non-empty/non-null fields from `override_spec` onto a copy of
    /// `self`.
    pub fn merged_with(&self, override_spec: Option<&BudgetSpec>) -> BudgetSpec {
        let mut out = self.clone();
        let Some(o) = override_spec else { return out };
        if !o.require_zero_missing_arms.is_empty() {
            out.require_zero_missing_arms = o.require_zero_missing_arms.clone();
        }
        if !o.max_chars_ratio_vs_shell.is_empty() {
            out.max_chars_ratio_vs_shell = o.max_chars_ratio_vs_shell.clone();
        }
        if o.max_warm_latency_ms.is_some() {
            out.max_warm_latency_ms = o.max_warm_latency_ms;
        }
        if !o.max_warm_latency_arms.is_empty() {
            out.max_warm_latency_arms = o.max_warm_latency_arms.clone();
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetConfig {
    #[serde(default)]
    pub defaults: BudgetSpec,
    #[serde(default)]
    pub tasks: BTreeMap<String, BudgetSpec>,
}

impl BudgetConfig {
    pub fn for_task(&self, task_id: &str) -> BudgetSpec {
        self.defaults.merged_with(self.tasks.get(task_id))
    }
}

/// Evaluate budgets for one arm, returning human-readable failures.
fn exit_code_failures(steps: &[StepResult], failures: &mut Vec<String>) {
    for step in steps {
        if step.exit_code != 0 {
            failures.push(format!(
                "step {} exited with code {} (command: {})",
                step.index, step.exit_code, step.command
            ));
        }
    }
}

fn missing_expected_failures(
    arm: &str,
    metrics: &ArmMetrics,
    budget: &BudgetSpec,
    failures: &mut Vec<String>,
) {
    if budget.require_zero_missing_arms.iter().any(|a| a == arm) && metrics.missing_expected > 0 {
        failures.push(format!(
            "missing_expected={} > 0 (missing: {})",
            metrics.missing_expected,
            metrics.missing_items.join("; ")
        ));
    }
}

fn ratio_failure(metrics: &ArmMetrics, limit: &f64, shell_chars: Option<usize>) -> Option<String> {
    match shell_chars {
        None => Some("cannot check chars ratio: shell arm missing".to_string()),
        Some(0) => Some("cannot check chars ratio: shell retrieved 0 chars".to_string()),
        Some(shell) => {
            let ratio = metrics.retrieved_chars as f64 / shell as f64;
            if ratio > *limit {
                Some(format!(
                    "retrieved_chars ratio {:.4} ({}/{}) > limit {:.4}",
                    ratio, metrics.retrieved_chars, shell, limit
                ))
            } else {
                None
            }
        }
    }
}

fn ratio_failures(
    arm: &str,
    metrics: &ArmMetrics,
    budget: &BudgetSpec,
    shell_chars: Option<usize>,
    failures: &mut Vec<String>,
) {
    if let Some(limit) = budget.max_chars_ratio_vs_shell.get(arm) {
        if let Some(msg) = ratio_failure(metrics, limit, shell_chars) {
            failures.push(msg);
        }
    }
}

fn warm_latency_failures(
    arm: &str,
    steps: &[StepResult],
    budget: &BudgetSpec,
    failures: &mut Vec<String>,
) {
    let Some(limit) = budget.max_warm_latency_ms else {
        return;
    };
    let applies = budget.max_warm_latency_arms.is_empty()
        || budget.max_warm_latency_arms.iter().any(|a| a == arm);
    if !applies {
        return;
    }
    for step in steps {
        if !step.cold && step.latency_ms > limit {
            failures.push(format!(
                "warm latency {} ms > {} ms at step {} ({})",
                step.latency_ms, limit, step.index, step.command
            ));
        }
    }
}

/// Evaluate budgets for one arm, returning human-readable failures.
pub fn evaluate_arm_budget(
    arm: &str,
    metrics: &ArmMetrics,
    steps: &[StepResult],
    budget: &BudgetSpec,
    shell_chars: Option<usize>,
) -> Vec<String> {
    let mut failures = Vec::new();
    exit_code_failures(steps, &mut failures);
    missing_expected_failures(arm, metrics, budget, &mut failures);
    ratio_failures(arm, metrics, budget, shell_chars, &mut failures);
    warm_latency_failures(arm, steps, budget, &mut failures);
    failures
}

/// Ratio of `arm_chars` to `shell_chars` rounded to 4 decimals for reports.
pub fn chars_ratio(arm_chars: usize, shell_chars: usize) -> Option<f64> {
    if shell_chars == 0 {
        return None;
    }
    Some((arm_chars as f64 / shell_chars as f64 * 10000.0).round() / 10000.0)
}

pub fn rounded2(v: f64) -> f64 {
    round2(v)
}
