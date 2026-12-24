//! Per-project `navrust.toml` configuration, discovery,
//! validation, runtime resolution helpers and the `navrust init` template.
//!
//! Discovery precedence:
//! 1. `NAVRUST_CONFIG` exact path (missing/invalid is an error, no fallback).
//! 2. Walk from cwd upward, stopping at and including the Cargo workspace
//!    root (or `NAVRUST_ROOT`), first `navrust.toml` wins; when no workspace
//!    resolves, walk to the filesystem root.
//! 3. Built-in defaults.
//!
//! Existing environment overrides (`NAVRUST_ROOT`, `NAVRUST_SOCKET`,
//! `RACLI_UNIX_SOCKET`) still take precedence over the corresponding config
//! behavior.

use crate::core::{
    canonical, root_hash, NavError, CODE_TOOL_DISABLED, DEFAULT_TEST_GLOBS, KNOWN_TOOL_NAMES,
    MIN_MAX_CHARS,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE_NAME: &str = "navrust.toml";
pub const CONFIG_ENV: &str = "NAVRUST_CONFIG";
pub const SUPPORTED_CONFIG_VERSION: u32 = 1;

pub const CONFIG_TEMPLATE: &str = include_str!("../templates/navrust.toml");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub message: String,
}

impl ConfigError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavConfig {
    pub version: u32,
    #[serde(default)]
    pub budgets: BudgetsConfig,
    #[serde(default)]
    pub outline: OutlineConfig,
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub grouping: GroupingConfig,
    #[serde(default)]
    pub tools: ToolsConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
}

impl Default for NavConfig {
    fn default() -> Self {
        Self {
            version: SUPPORTED_CONFIG_VERSION,
            budgets: BudgetsConfig::default(),
            outline: OutlineConfig::default(),
            daemon: DaemonConfig::default(),
            grouping: GroupingConfig::default(),
            tools: ToolsConfig::default(),
            logging: LoggingConfig::default(),
        }
    }
}

fn default_budgets_max_chars() -> usize {
    8000
}
fn default_budgets_max_chars_cap() -> usize {
    32000
}
fn default_outline_depth() -> u8 {
    2
}
fn default_outline_visibility() -> String {
    "all".to_string()
}
fn default_test_globs() -> Vec<String> {
    DEFAULT_TEST_GLOBS.iter().map(|s| s.to_string()).collect()
}
fn default_auto_start() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonConfig {
    #[serde(default = "default_auto_start")]
    pub auto_start: bool,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self { auto_start: true }
    }
}

/// Pure env/config precedence for `[daemon] auto_start`.
pub fn resolve_auto_start(config_value: bool, env_value: Option<&str>) -> bool {
    match env_value.map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => config_value,
    }
}

/// Whether `navrust mcp` may auto-start a daemon for this process/request.
pub fn auto_start_enabled(config: &DaemonConfig) -> bool {
    resolve_auto_start(
        config.auto_start,
        std::env::var("NAVRUST_AUTO_START").ok().as_deref(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetsConfig {
    #[serde(default = "default_budgets_max_chars")]
    pub max_chars: usize,
    #[serde(default = "default_budgets_max_chars_cap")]
    pub max_chars_cap: usize,
}

impl Default for BudgetsConfig {
    fn default() -> Self {
        Self {
            max_chars: default_budgets_max_chars(),
            max_chars_cap: default_budgets_max_chars_cap(),
        }
    }
}

impl BudgetsConfig {
    /// Hard floor stays [`MIN_MAX_CHARS`] (1000). A configured cap below the
    /// floor is effectively raised to the floor by the runtime clamp.
    pub fn effective_cap(&self) -> usize {
        self.max_chars_cap.max(MIN_MAX_CHARS)
    }

    /// Resolve a requested `max_chars` (or `None` for omitted) against the
    /// configured default/cap and the 1000-char hard floor.
    pub fn resolve(&self, requested: Option<i64>) -> usize {
        let lower = MIN_MAX_CHARS as i64;
        let upper = self.effective_cap() as i64;
        let n = requested.unwrap_or(self.max_chars as i64);
        n.clamp(lower, upper) as usize
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutlineConfig {
    #[serde(default = "default_outline_depth")]
    pub depth: u8,
    #[serde(default)]
    pub imports: bool,
    #[serde(default)]
    pub tests: bool,
    #[serde(default = "default_outline_visibility")]
    pub visibility: String,
}

impl Default for OutlineConfig {
    fn default() -> Self {
        Self {
            depth: default_outline_depth(),
            imports: false,
            tests: false,
            visibility: default_outline_visibility(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupingConfig {
    #[serde(default = "default_test_globs")]
    pub test_globs: Vec<String>,
}

impl Default for GroupingConfig {
    fn default() -> Self {
        Self {
            test_globs: default_test_globs(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ToolsConfig {
    #[serde(default)]
    pub disabled: Vec<String>,
}

fn default_retention_days() -> i64 {
    30
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggingConfig {
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default = "default_retention_days")]
    pub retention_days: i64,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            dir: None,
            retention_days: default_retention_days(),
        }
    }
}

fn config_err(path: &Path, key: &str, detail: impl Into<String>) -> ConfigError {
    ConfigError::new(format!(
        "invalid config {}: {} {}",
        path.display(),
        key,
        detail.into()
    ))
}

impl NavConfig {
    /// Validate every value and range; error text names the config path and
    /// the offending key.
    pub fn validate(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate_version_and_budgets(path)?;
        self.validate_outline(path)?;
        self.validate_grouping(path)?;
        self.validate_tools(path)?;
        self.validate_logging(path)
    }

    fn validate_version_and_budgets(&self, path: &Path) -> Result<(), ConfigError> {
        if self.version != SUPPORTED_CONFIG_VERSION {
            return Err(config_err(
                path,
                "version",
                format!(
                    "must be {} (got {})",
                    SUPPORTED_CONFIG_VERSION, self.version
                ),
            ));
        }
        if self.budgets.max_chars < 1 {
            return Err(config_err(
                path,
                "budgets.max_chars",
                format!("must be >= 1 (got {})", self.budgets.max_chars),
            ));
        }
        if self.budgets.max_chars_cap < self.budgets.max_chars {
            return Err(config_err(
                path,
                "budgets.max_chars_cap",
                format!(
                    "must be >= budgets.max_chars ({} < {})",
                    self.budgets.max_chars_cap, self.budgets.max_chars
                ),
            ));
        }
        Ok(())
    }

    fn validate_outline(&self, path: &Path) -> Result<(), ConfigError> {
        if !(1..=3).contains(&self.outline.depth) {
            return Err(config_err(
                path,
                "outline.depth",
                format!("must be 1, 2 or 3 (got {})", self.outline.depth),
            ));
        }
        if !matches!(
            self.outline.visibility.as_str(),
            "all" | "public" | "private"
        ) {
            return Err(config_err(
                path,
                "outline.visibility",
                format!(
                    "must be \"all\", \"public\" or \"private\" (got \"{}\")",
                    self.outline.visibility
                ),
            ));
        }
        Ok(())
    }

    fn validate_grouping(&self, path: &Path) -> Result<(), ConfigError> {
        if self.grouping.test_globs.is_empty() {
            return Err(config_err(
                path,
                "grouping.test_globs",
                "must contain at least one pattern".to_string(),
            ));
        }
        for (idx, raw) in self.grouping.test_globs.iter().enumerate() {
            let key = format!("grouping.test_globs[{idx}]");
            if raw.trim().is_empty() {
                return Err(config_err(path, &key, "must be a non-empty glob"));
            }
            if let Err(e) = crate::core::compile_glob(raw, false) {
                return Err(config_err(
                    path,
                    &key,
                    format!("is not a valid glob '{raw}': {e}"),
                ));
            }
        }
        Ok(())
    }

    fn validate_tools(&self, path: &Path) -> Result<(), ConfigError> {
        for name in &self.tools.disabled {
            if !KNOWN_TOOL_NAMES.contains(&name.as_str()) {
                return Err(config_err(
                    path,
                    "tools.disabled",
                    format!(
                        "contains unknown tool '{name}' (known tools: {})",
                        KNOWN_TOOL_NAMES.join(", ")
                    ),
                ));
            }
        }
        Ok(())
    }

    fn validate_logging(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(dir) = &self.logging.dir {
            if dir.trim().is_empty() {
                return Err(config_err(
                    path,
                    "logging.dir",
                    "must be a non-empty path when set".to_string(),
                ));
            }
        }
        if self.logging.retention_days < 0 {
            return Err(config_err(
                path,
                "logging.retention_days",
                format!("must be >= 0 (got {})", self.logging.retention_days),
            ));
        }
        Ok(())
    }
}

/// Parse TOML text and validate it, attributing errors to `path`.
pub fn parse_config_text(text: &str, path: &Path) -> Result<NavConfig, ConfigError> {
    let config: NavConfig = toml::from_str(text)
        .map_err(|e| ConfigError::new(format!("invalid config {}: {e}", path.display())))?;
    config.validate(path)?;
    Ok(config)
}

/// Read and validate an explicit config file.
pub fn load_config_file(path: &Path) -> Result<NavConfig, ConfigError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| ConfigError::new(format!("cannot read config {}: {e}", path.display())))?;
    parse_config_text(&text, path)
}

/// One loaded config plus the file it came from (if any).
#[derive(Debug, Clone, Default)]
pub struct LoadedConfig {
    pub config: NavConfig,
    pub path: Option<PathBuf>,
}

impl LoadedConfig {
    /// Load config using the process environment but reusing an already
    /// resolved workspace root instead of running `cargo metadata` again.
    pub fn load_with_workspace_root(workspace_root: &Path) -> Result<Self, ConfigError> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let config_env = std::env::var(CONFIG_ENV).ok();
        let root_env = std::env::var("NAVRUST_ROOT").ok();
        Self::load_from_with_workspace_root(
            &cwd,
            config_env.as_deref(),
            root_env.as_deref(),
            Some(workspace_root),
        )
    }

    /// Pure discovery entry used by tests and `load`.
    pub fn load_from(
        cwd: &Path,
        config_env: Option<&str>,
        navrust_root_env: Option<&str>,
    ) -> Result<Self, ConfigError> {
        Self::load_from_with_workspace_root(cwd, config_env, navrust_root_env, None)
    }

    /// Pure discovery entry with an optional already-resolved workspace root.
    pub fn load_from_with_workspace_root(
        cwd: &Path,
        config_env: Option<&str>,
        navrust_root_env: Option<&str>,
        workspace_root: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        match find_config_path_with_workspace_root(
            cwd,
            config_env,
            navrust_root_env,
            workspace_root,
        )? {
            Some(path) => {
                let config = load_config_file(&path)?;
                Ok(Self {
                    config,
                    path: Some(path),
                })
            }
            None => Ok(Self::default()),
        }
    }
}

/// Determine the workspace root used to bound upward discovery, reusing an
/// already-resolved workspace root when provided.
fn workspace_root_for_config(
    cwd: &Path,
    navrust_root_env: Option<&str>,
    workspace_root_hint: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(r) = navrust_root_env {
        if !r.trim().is_empty() {
            return Some(canonical(Path::new(r.trim())));
        }
    }
    if let Some(hint) = workspace_root_hint {
        return Some(canonical(hint));
    }
    let mut cmd = cargo_metadata::MetadataCommand::new();
    cmd.current_dir(cwd).no_deps();
    cmd.exec()
        .ok()
        .map(|meta| canonical(Path::new(meta.workspace_root.as_str())))
}

/// Find the config file using an optional already-resolved workspace root.
pub fn find_config_path_with_workspace_root(
    cwd: &Path,
    config_env: Option<&str>,
    navrust_root_env: Option<&str>,
    workspace_root_hint: Option<&Path>,
) -> Result<Option<PathBuf>, ConfigError> {
    if let Some(raw) = config_env {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::new(format!("{CONFIG_ENV} is set but empty")));
        }
        return Ok(Some(PathBuf::from(trimmed)));
    }
    let cwd_c = canonical(cwd);
    let workspace = workspace_root_for_config(&cwd_c, navrust_root_env, workspace_root_hint);
    let mut dir = Some(cwd_c.as_path());
    while let Some(d) = dir {
        let candidate = d.join(CONFIG_FILE_NAME);
        if candidate.is_file() {
            return Ok(Some(candidate));
        }
        if candidate.exists() && !candidate.is_file() {
            return Err(ConfigError::new(format!(
                "config path {} is not a file",
                candidate.display()
            )));
        }
        if let Some(ws) = &workspace {
            if d == ws.as_path() {
                break;
            }
        }
        dir = d.parent();
    }
    // If an explicit/workspace root is not an ancestor of cwd, still allow
    // its navrust.toml as the workspace-level configuration.
    if let Some(ws) = &workspace {
        if !cwd_c.starts_with(ws) {
            let candidate = ws.join(CONFIG_FILE_NAME);
            if candidate.is_file() {
                return Ok(Some(candidate));
            }
        }
    }
    Ok(None)
}

/// Resolve the per-workspace state/log directory for a config:
/// `<base>/<root-hash>`. `logging.dir` may be absolute, `~`-relative, or
/// relative to the workspace root; default base is `$XDG_STATE_HOME/navrust`
/// or `~/.local/state/navrust` (via `crate::core::default_state_base`).
pub fn state_dir_for_config(root: &Path, config: &NavConfig) -> PathBuf {
    let base = match config
        .logging
        .dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let expanded = crate::core::expand_tilde(raw);
            if expanded.is_absolute() {
                expanded
            } else {
                root.join(expanded)
            }
        }
        None => crate::core::default_state_base(),
    };
    base.join(root_hash(root))
}

/// Structured tool error for `[tools] disabled`.
pub fn disabled_tool_error(tool: &str, config_path: Option<&Path>) -> NavError {
    let path = config_path
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| CONFIG_FILE_NAME.to_string());
    NavError::new(
        CODE_TOOL_DISABLED,
        format!("tool '{tool}' is disabled in {CONFIG_FILE_NAME}"),
        format!(
            "remove '{tool}' from [tools] disabled in {path}, then restart the daemon and MCP frontend"
        ),
    )
}

/// Resolve `max_chars` from tool args using configured default/cap and the
/// 1000-char hard floor.
pub fn parse_max_chars_with(args: &Value, budgets: &BudgetsConfig) -> crate::core::NResult<usize> {
    match args.get("max_chars") {
        None | Some(Value::Null) => Ok(budgets.resolve(None)),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| NavError::invalid_args("max_chars must be an integer"))?;
            Ok(budgets.resolve(Some(n)))
        }
    }
}

/// Write the commented default template to `<root>/navrust.toml`.
pub fn init_config(root: &Path, force: bool) -> Result<PathBuf, ConfigError> {
    let path = root.join(CONFIG_FILE_NAME);
    if path.exists() && !force {
        return Err(ConfigError::new(format!(
            "{} already exists (use `navrust init --force` to overwrite)",
            path.display()
        )));
    }
    std::fs::write(&path, CONFIG_TEMPLATE)
        .map_err(|e| ConfigError::new(format!("cannot write {}: {e}", path.display())))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::CONFIG_TEMPLATE;

    #[test]
    fn readme_schema_contains_config_template() {
        assert!(include_str!("../README.md").contains(CONFIG_TEMPLATE));
    }
}
