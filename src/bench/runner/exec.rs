use crate::bench::metrics::*;
use crate::bench::runner::options::{RunOptions, StepDef, TaskDef, TaskFile};
use crate::bench::runner::report::{
    build_summary, print_summary_table, render_markdown, step_report, ArmReport, CleanupReport,
    Report, SummaryReport, TaskReport,
};
use crate::bench::runner::ARM_ORDER;
use crate::core::{canonical, send_sigterm, socket_path_with_env};
use crate::outln;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn run_capture(mut cmd: Command) -> Result<(String, String, i32), String> {
    let out = cmd.output().map_err(|e| format!("failed to spawn: {e}"))?;
    Ok((
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    ))
}

fn git_head(root: &Path) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(["rev-parse", "HEAD"]);
    let (stdout, stderr, code) = run_capture(cmd)?;
    if code != 0 {
        return Err(format!(
            "git rev-parse HEAD failed in {}: {}",
            root.display(),
            stderr.trim()
        ));
    }
    Ok(stdout.trim().to_string())
}

fn git_status(root: &Path) -> Vec<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(["status", "--short"]);
    match run_capture(cmd) {
        Ok((stdout, _, 0)) => stdout.lines().map(|l| l.to_string()).collect(),
        _ => Vec::new(),
    }
}

fn navrust_version(bin: &str) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.arg("--version");
    let (stdout, stderr, code) = run_capture(cmd)?;
    if code != 0 {
        return Err(format!("{} --version failed: {}", bin, stderr.trim()));
    }
    Ok(stdout.trim().to_string())
}

struct DaemonHandle {
    child: Child,
    socket: PathBuf,
    stopped: bool,
}

impl DaemonHandle {
    fn start(navrust_bin: &str, root: &Path, log_path: &Path) -> Result<Self, String> {
        let log = File::create(log_path)
            .map_err(|e| format!("cannot create daemon log {}: {e}", log_path.display()))?;
        let log2 = log
            .try_clone()
            .map_err(|e| format!("cannot clone daemon log handle: {e}"))?;
        let mut cmd = Command::new(navrust_bin);
        cmd.arg("serve")
            .current_dir(root)
            .env("NAVRUST_ROOT", root)
            .env_remove("NAVRUST_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log2));
        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "cannot start `{navrust_bin} serve` in {}: {e}",
                root.display()
            )
        })?;
        let socket = socket_path_with_env(&canonical(root), None);
        let start = Instant::now();
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "navrust serve exited early with {status}; see {}",
                    log_path.display()
                ));
            }
            if socket.exists() && std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                return Ok(Self {
                    child,
                    socket,
                    stopped: false,
                });
            }
            if start.elapsed() > Duration::from_secs(30) {
                let _ = send_sigterm(child.id());
                let _ = child.wait();
                return Err(format!(
                    "timed out waiting for daemon socket {}; see {}",
                    socket.display(),
                    log_path.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn stop(&mut self) -> CleanupReport {
        if !self.stopped {
            let pid = self.child.id();
            let _ = send_sigterm(pid);
            let mut exited = false;
            for _ in 0..150 {
                if let Ok(Some(_)) = self.child.try_wait() {
                    exited = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !exited {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
            self.stopped = true;
        }
        let mut socket_removed = !self.socket.exists();
        for _ in 0..50 {
            if !self.socket.exists() {
                socket_removed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        CleanupReport {
            daemon_stopped: true,
            socket_removed,
        }
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = self.stop();
        }
    }
}

fn apply_root_env(cmd: &mut Command, root: &Path) {
    cmd.current_dir(root)
        .env("NAVRUST_ROOT", root)
        .env_remove("NAVRUST_SOCKET");
}

fn invalid_step_result(index: usize, cold: bool, latency_ms: u64) -> StepResult {
    StepResult {
        index,
        kind: StepKind::Shell,
        command: String::new(),
        stdout: String::new(),
        stderr: "invalid step: missing shell or navrust\n".to_string(),
        exit_code: -1,
        latency_ms,
        cold,
    }
}

fn run_step(def: &StepDef, index: usize, root: &Path, navrust_bin: &str, cold: bool) -> StepResult {
    let start = Instant::now();
    let (kind, command, output) = if let Some(shell) = &def.shell {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(shell);
        apply_root_env(&mut cmd, root);
        (StepKind::Shell, shell.clone(), cmd.output())
    } else if let Some(call) = &def.navrust {
        let args_json = serde_json::to_string(&call.args).unwrap_or_else(|_| "{}".to_string());
        let display = format!("{} call {} '{}'", navrust_bin, call.tool, args_json);
        let mut cmd = Command::new(navrust_bin);
        cmd.arg("call").arg(&call.tool).arg(&args_json);
        apply_root_env(&mut cmd, root);
        (StepKind::Navrust, display, cmd.output())
    } else {
        let latency_ms = start.elapsed().as_millis() as u64;
        return invalid_step_result(index, cold, latency_ms);
    };
    let latency_ms = start.elapsed().as_millis() as u64;
    match output {
        Ok(out) => StepResult {
            index,
            kind,
            command,
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            exit_code: out.status.code().unwrap_or(-1),
            latency_ms,
            cold,
        },
        Err(e) => StepResult {
            index,
            kind,
            command,
            stdout: String::new(),
            stderr: format!("failed to spawn step: {e}\n"),
            exit_code: -1,
            latency_ms,
            cold,
        },
    }
}

fn run_arm_steps(
    task: &TaskDef,
    arm: &str,
    root: &Path,
    navrust_bin: &str,
    seen_navrust: &mut bool,
) -> (Vec<StepResult>, ArmMetrics) {
    let mut steps: Vec<StepResult> = Vec::new();
    for (i, step_def) in task.arms[arm].iter().enumerate() {
        let cold = step_def.navrust.is_some() && !*seen_navrust;
        if step_def.navrust.is_some() {
            *seen_navrust = true;
        }
        steps.push(run_step(step_def, i, root, navrust_bin, cold));
    }
    let metrics = compute_arm_metrics(&steps, &task.expected);
    (steps, metrics)
}

fn build_arm_report(
    arm: &str,
    steps: &[StepResult],
    metrics: &ArmMetrics,
    budget: &BudgetSpec,
    shell_chars: Option<usize>,
) -> (ArmReport, bool) {
    let failures = evaluate_arm_budget(arm, metrics, steps, budget, shell_chars);
    let budget_pass = failures.is_empty();
    let ratio = shell_chars.and_then(|s| chars_ratio(metrics.retrieved_chars, s));
    let report = ArmReport {
        arm: arm.to_string(),
        calls: metrics.calls,
        retrieved_chars: metrics.retrieved_chars,
        estimated_tokens: rounded2(metrics.estimated_tokens),
        total_latency_ms: metrics.total_latency_ms,
        duplicate_chars: metrics.duplicate_chars,
        missing_expected: metrics.missing_expected,
        missing_items: metrics.missing_items.clone(),
        replay_weighted_tokens: rounded2(metrics.replay_weighted_tokens),
        max_warm_latency_ms: metrics.max_warm_latency_ms,
        chars_ratio_vs_shell: ratio,
        budget_pass,
        budget_failures: failures,
        steps: steps.iter().map(step_report).collect(),
    };
    (report, !budget_pass)
}

fn run_task(
    task: &TaskDef,
    budget: &BudgetSpec,
    root: &Path,
    navrust_bin: &str,
    seen_navrust: &mut bool,
) -> (TaskReport, bool) {
    let mut arm_steps: Vec<(String, Vec<StepResult>, ArmMetrics)> = Vec::new();
    for arm in ARM_ORDER {
        let (steps, metrics) = run_arm_steps(task, arm, root, navrust_bin, seen_navrust);
        arm_steps.push((arm.to_string(), steps, metrics));
    }
    let shell_chars = arm_steps
        .iter()
        .find(|(a, _, _)| a == "shell")
        .map(|(_, _, m)| m.retrieved_chars);
    let mut arm_reports: Vec<ArmReport> = Vec::new();
    let mut any_budget_fail = false;
    for (arm, steps, metrics) in &arm_steps {
        let (report, failed) = build_arm_report(arm, steps, metrics, budget, shell_chars);
        if failed {
            any_budget_fail = true;
        }
        arm_reports.push(report);
    }
    let task_report = TaskReport {
        id: task.id.clone(),
        title: task.title.clone(),
        question: task.question.clone(),
        expected_count: task.expected.len(),
        arms: arm_reports,
    };
    (task_report, any_budget_fail)
}

fn run_all_tasks(task_file: &TaskFile, root: &Path, navrust_bin: &str) -> (Vec<TaskReport>, bool) {
    let mut task_reports: Vec<TaskReport> = Vec::new();
    let mut any_budget_fail = false;
    let mut seen_navrust = false;
    for task in &task_file.tasks {
        let budget = task_file.budgets.for_task(&task.id);
        let (task_report, failed) = run_task(task, &budget, root, navrust_bin, &mut seen_navrust);
        if failed {
            any_budget_fail = true;
        }
        task_reports.push(task_report);
    }
    (task_reports, any_budget_fail)
}

struct ReportInputs<'a> {
    opts: &'a RunOptions,
    root: PathBuf,
    actual_head: String,
    workspace_status: Vec<String>,
    version: String,
    date: String,
    task_file: &'a TaskFile,
    task_reports: Vec<TaskReport>,
    cleanup: CleanupReport,
}

fn assemble_report(inputs: ReportInputs<'_>, summary: SummaryReport) -> Report {
    let opts = inputs.opts;
    Report {
        workspace_root: inputs.root.display().to_string(),
        workspace_head: inputs.actual_head,
        workspace_status: inputs.workspace_status,
        navrust_version: inputs.version,
        navrust_binary: opts.navrust_bin.clone(),
        date: inputs.date,
        generated_at: chrono::Utc::now().to_rfc3339(),
        command: format!(
            "bench/run --root {} --tasks {} --navrust-bin {}",
            opts.workspace_root.display(),
            opts.tasks_path.display(),
            opts.navrust_bin
        ),
        budgets: inputs.task_file.budgets.clone(),
        tasks: inputs.task_reports,
        summary,
        cleanup: inputs.cleanup,
    }
}

fn write_reports(report: &Report, report_dir: &Path) -> Result<(), String> {
    let json_path = report_dir.join("report.json");
    let md_path = report_dir.join("report.md");
    std::fs::write(
        &json_path,
        serde_json::to_string_pretty(report).unwrap_or_default(),
    )
    .map_err(|e| format!("cannot write {}: {e}", json_path.display()))?;
    std::fs::write(&md_path, render_markdown(report))
        .map_err(|e| format!("cannot write {}: {e}", md_path.display()))?;
    print_summary_table(report);
    outln!(
        "report written: {} and {}",
        md_path.display(),
        json_path.display()
    );
    outln!("Workspace HEAD: {}", report.workspace_head);
    outln!("budgets pass: {}", report.summary.budgets_pass);
    Ok(())
}

fn verify_head(task_file: &TaskFile, root: &Path) -> Result<String, String> {
    let actual_head = git_head(root)?;
    if actual_head != task_file.workspace_head {
        return Err(format!(
            "workspace HEAD mismatch: bench/tasks.json was verified against {} but {} is at {}. Re-verify expected answers for the new commit and update bench/tasks.json `workspace_head`.",
            task_file.workspace_head, root.display(), actual_head
        ));
    }
    Ok(actual_head)
}

pub fn run_benchmark(opts: &RunOptions) -> Result<i32, String> {
    let task_file = crate::bench::runner::load_task_file(&opts.tasks_path)?;
    let root = canonical(&opts.workspace_root);
    let actual_head = verify_head(&task_file, &root)?;
    let version = navrust_version(&opts.navrust_bin)?;
    let date = opts
        .date
        .clone()
        .unwrap_or_else(|| chrono::Utc::now().format("%Y-%m-%d").to_string());
    let report_dir = opts.reports_dir.join(&date);
    std::fs::create_dir_all(&report_dir)
        .map_err(|e| format!("cannot create report dir {}: {e}", report_dir.display()))?;
    let daemon_log = report_dir.join("daemon.log");
    let mut daemon = DaemonHandle::start(&opts.navrust_bin, &root, &daemon_log)?;
    let workspace_status = git_status(&root);
    let (task_reports, any_budget_fail) = run_all_tasks(&task_file, &root, &opts.navrust_bin);
    let cleanup = daemon.stop();
    let summary = build_summary(&task_reports, task_file.budgets.clone());
    let inputs = ReportInputs {
        opts,
        root,
        actual_head,
        workspace_status,
        version,
        date,
        task_file: &task_file,
        task_reports,
        cleanup,
    };
    let mut report = assemble_report(inputs, summary);
    report.summary.budgets_pass = !any_budget_fail;
    write_reports(&report, &report_dir)?;
    Ok(if any_budget_fail { 1 } else { 0 })
}
