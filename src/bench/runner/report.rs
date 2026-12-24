use crate::bench::metrics::*;
use crate::bench::runner::ARM_ORDER;
use crate::outln;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub struct StepReport {
    pub index: usize,
    pub kind: StepKind,
    pub command: String,
    pub exit_code: i32,
    pub stdout_chars: usize,
    pub stderr_chars: usize,
    pub chars: usize,
    pub latency_ms: u64,
    pub cold: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArmReport {
    pub arm: String,
    pub calls: usize,
    pub retrieved_chars: usize,
    pub estimated_tokens: f64,
    pub total_latency_ms: u64,
    pub duplicate_chars: usize,
    pub missing_expected: usize,
    pub missing_items: Vec<String>,
    pub replay_weighted_tokens: f64,
    pub max_warm_latency_ms: u64,
    pub chars_ratio_vs_shell: Option<f64>,
    pub budget_pass: bool,
    pub budget_failures: Vec<String>,
    pub steps: Vec<StepReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskReport {
    pub id: String,
    pub title: String,
    pub question: String,
    pub expected_count: usize,
    pub arms: Vec<ArmReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SummaryReport {
    pub total_retrieved_chars: BTreeMap<String, usize>,
    pub reduction_vs_shell_pct: BTreeMap<String, f64>,
    pub overall_reduction_pct: f64,
    pub zero_missing_all_arms: bool,
    pub zero_missing_required_arms: bool,
    pub budgets_pass: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanupReport {
    pub daemon_stopped: bool,
    pub socket_removed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub workspace_root: String,
    pub workspace_head: String,
    pub workspace_status: Vec<String>,
    pub navrust_version: String,
    pub navrust_binary: String,
    pub date: String,
    pub generated_at: String,
    pub command: String,
    pub budgets: BudgetConfig,
    pub tasks: Vec<TaskReport>,
    pub summary: SummaryReport,
    pub cleanup: CleanupReport,
}

pub(crate) fn step_report(s: &StepResult) -> StepReport {
    StepReport {
        index: s.index,
        kind: s.kind,
        command: s.command.clone(),
        exit_code: s.exit_code,
        stdout_chars: s.stdout_chars(),
        stderr_chars: s.stderr_chars(),
        chars: s.returned_chars(),
        latency_ms: s.latency_ms,
        cold: s.cold,
    }
}

pub(crate) fn build_summary(tasks: &[TaskReport], budgets: BudgetConfig) -> SummaryReport {
    let mut total_retrieved_chars: BTreeMap<String, usize> = BTreeMap::new();
    for arm in ARM_ORDER {
        let sum: usize = tasks
            .iter()
            .filter_map(|t| t.arms.iter().find(|a| a.arm == arm))
            .map(|a| a.retrieved_chars)
            .sum();
        total_retrieved_chars.insert(arm.to_string(), sum);
    }
    let shell_total = *total_retrieved_chars.get("shell").unwrap_or(&0);
    let mut reduction_vs_shell_pct: BTreeMap<String, f64> = BTreeMap::new();
    for arm in ARM_ORDER {
        let arm_total = *total_retrieved_chars.get(arm).unwrap_or(&0);
        let pct = if shell_total == 0 {
            0.0
        } else {
            rounded2((1.0 - arm_total as f64 / shell_total as f64) * 100.0)
        };
        reduction_vs_shell_pct.insert(arm.to_string(), pct);
    }
    let zero_missing_all_arms = tasks
        .iter()
        .all(|t| t.arms.iter().all(|a| a.missing_expected == 0));
    let zero_missing_required_arms = tasks.iter().all(|t| {
        let b = budgets.for_task(&t.id);
        t.arms.iter().all(|a| {
            !b.require_zero_missing_arms.iter().any(|x| x == &a.arm) || a.missing_expected == 0
        })
    });
    let overall_reduction_pct = *reduction_vs_shell_pct
        .get("navrust_context")
        .unwrap_or(&0.0);
    SummaryReport {
        total_retrieved_chars,
        reduction_vs_shell_pct,
        overall_reduction_pct,
        zero_missing_all_arms,
        zero_missing_required_arms,
        budgets_pass: false, // filled in by run_benchmark from per-arm budget results
    }
}

fn render_markdown_header(report: &Report) -> String {
    let mut s = String::new();
    s.push_str("# NavRust navigation benchmark\n\n");
    s.push_str(&format!("- Workspace root: `{}`\n", report.workspace_root));
    s.push_str(&format!("- Workspace HEAD: `{}`\n", report.workspace_head));
    s.push_str(&format!(
        "- NavRust version: `{}` (`{}`)\n",
        report.navrust_version, report.navrust_binary
    ));
    s.push_str(&format!("- Date: `{}`\n", report.date));
    s.push_str(&format!("- Generated at: `{}`\n", report.generated_at));
    s.push_str(&format!("- Command: `{}`\n", report.command));
    s.push_str(&format!(
        "- Budgets pass: **{}**\n",
        report.summary.budgets_pass
    ));
    s.push_str(&format!(
        "- Cleanup: daemon_stopped={}, socket_removed={}\n\n",
        report.cleanup.daemon_stopped, report.cleanup.socket_removed
    ));
    s
}

fn render_markdown_summary(report: &Report) -> String {
    let mut s = String::new();
    s.push_str("## Summary\n\n");
    s.push_str("| arm | total retrieved chars | reduction vs shell |\n");
    s.push_str("| --- | ---: | ---: |\n");
    for arm in ARM_ORDER {
        let chars = report
            .summary
            .total_retrieved_chars
            .get(arm)
            .copied()
            .unwrap_or(0);
        let red = report
            .summary
            .reduction_vs_shell_pct
            .get(arm)
            .copied()
            .unwrap_or(0.0);
        s.push_str(&format!("| {} | {} | {:.2}% |\n", arm, chars, red));
    }
    s.push_str(&format!(
        "\n- Zero missing expected items (all arms): **{}**\n- Zero missing expected items (required arms): **{}**\n- Overall reduction (`navrust_context` vs `shell`): **{:.2}%**\n\n",
        report.summary.zero_missing_all_arms,
        report.summary.zero_missing_required_arms,
        report.summary.overall_reduction_pct
    ));
    s
}

fn render_task_header(task: &TaskReport) -> String {
    let mut s = String::new();
    s.push_str(&format!("## Task `{}` — {}\n\n", task.id, task.title));
    s.push_str(&format!("Question: {}\n\n", task.question));
    s.push_str(&format!("Expected items: {}\n\n", task.expected_count));
    s.push_str("| arm | calls | chars | est tokens | total latency ms | max warm ms | dup chars | missing | replay-weighted tokens | ratio vs shell | budget |\n");
    s.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    s
}

fn render_task_arm_table(task: &TaskReport) -> String {
    let mut s = String::new();
    for arm in &task.arms {
        let ratio = arm
            .chars_ratio_vs_shell
            .map(|r| format!("{:.4}", r))
            .unwrap_or_else(|| "-".to_string());
        s.push_str(&format!(
            "| {} | {} | {} | {:.2} | {} | {} | {} | {} | {:.2} | {} | {} |\n",
            arm.arm,
            arm.calls,
            arm.retrieved_chars,
            arm.estimated_tokens,
            arm.total_latency_ms,
            arm.max_warm_latency_ms,
            arm.duplicate_chars,
            arm.missing_expected,
            arm.replay_weighted_tokens,
            ratio,
            if arm.budget_pass { "PASS" } else { "FAIL" }
        ));
    }
    s
}

fn render_task_failures(task: &TaskReport) -> String {
    let mut s = String::new();
    for arm in &task.arms {
        if !arm.budget_failures.is_empty() {
            s.push_str(&format!("\nBudget failures for `{}`:\n", arm.arm));
            for f in &arm.budget_failures {
                s.push_str(&format!("- {}\n", f));
            }
        }
        if !arm.missing_items.is_empty() {
            s.push_str(&format!(
                "\nMissing expected items for `{}`: {}\n",
                arm.arm,
                arm.missing_items.join("; ")
            ));
        }
    }
    s
}

fn render_task_raw_steps(task: &TaskReport) -> String {
    let mut s = String::new();
    s.push_str("\n### Raw commands / tools\n\n");
    for arm in &task.arms {
        s.push_str(&format!("**{}**\n\n", arm.arm));
        for st in &arm.steps {
            s.push_str(&format!(
                "{}. `{}` — exit={}, chars={} (stdout={}, stderr={}), latency={}ms{}\n",
                st.index + 1,
                st.command,
                st.exit_code,
                st.chars,
                st.stdout_chars,
                st.stderr_chars,
                st.latency_ms,
                if st.cold { " [cold]" } else { "" }
            ));
        }
        s.push('\n');
    }
    s
}

pub(crate) fn render_markdown(report: &Report) -> String {
    let mut s = String::new();
    s.push_str(&render_markdown_header(report));
    s.push_str(&render_markdown_summary(report));
    for task in &report.tasks {
        s.push_str(&render_task_header(task));
        s.push_str(&render_task_arm_table(task));
        s.push_str(&render_task_failures(task));
        s.push_str(&render_task_raw_steps(task));
    }
    s
}

pub(crate) fn print_summary_table(report: &Report) {
    outln!("| task | arm | calls | chars | est tokens | latency ms | dup chars | missing | replay tokens | budget |");
    outln!("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |");
    for task in &report.tasks {
        for arm in &task.arms {
            outln!(
                "| {} | {} | {} | {} | {:.2} | {} | {} | {} | {:.2} | {} |",
                task.id,
                arm.arm,
                arm.calls,
                arm.retrieved_chars,
                arm.estimated_tokens,
                arm.total_latency_ms,
                arm.duplicate_chars,
                arm.missing_expected,
                arm.replay_weighted_tokens,
                if arm.budget_pass { "PASS" } else { "FAIL" }
            );
        }
    }
    outln!(
        "Total retrieved chars: {:?}",
        report.summary.total_retrieved_chars
    );
    outln!(
        "Reduction vs shell (%): {:?}",
        report.summary.reduction_vs_shell_pct
    );
}
