use etcetera::base_strategy::BaseStrategy;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    hex::encode(h.finalize())
}
pub fn root_hash(root: &Path) -> String {
    sha256_hex(&root.to_string_lossy())[..16].to_string()
}
pub fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Build a `file://` URI with percent-encoded path segments (spaces, `#`, ...),
/// falling back to the raw string when URL conversion fails.
pub fn path_to_file_uri(path: &Path) -> String {
    url::Url::from_file_path(path)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", path.display()))
}
pub fn resolve_root() -> PathBuf {
    if let Ok(r) = std::env::var("NAVRUST_ROOT") {
        if !r.trim().is_empty() {
            return canonical(Path::new(r.trim()));
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // Typed `cargo metadata` via the cargo_metadata crate (0.23.x API);
    // its packages/resolve graph can serve future dependency tools.
    let mut cmd = cargo_metadata::MetadataCommand::new();
    cmd.current_dir(&cwd).no_deps();
    if let Ok(meta) = cmd.exec() {
        return canonical(Path::new(meta.workspace_root.as_str()));
    }
    canonical(&cwd)
}
pub fn socket_path_for(root: &Path) -> PathBuf {
    socket_path_with_env(root, std::env::var("NAVRUST_SOCKET").ok().as_deref())
}
pub fn socket_path_with_env(root: &Path, env_override: Option<&str>) -> PathBuf {
    if let Some(s) = env_override {
        if !s.trim().is_empty() {
            return PathBuf::from(s.trim());
        }
    }
    PathBuf::from(format!("/tmp/navrust-{}.sock", root_hash(root)))
}
/// Pure helper for the default NavRust state base: `$XDG_STATE_HOME/navrust`
/// when an XDG state dir is available, else `<home>/.local/state/navrust`.
pub fn default_state_base_from(xdg_state_dir: Option<&Path>, home: Option<&Path>) -> PathBuf {
    match xdg_state_dir {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join("navrust"),
        _ => home
            .unwrap_or_else(|| Path::new("."))
            .join(".local/state/navrust"),
    }
}

/// Default state base using etcetera's XDG strategy: `$XDG_STATE_HOME/navrust`
/// if set, else `~/.local/state/navrust`.
pub fn default_state_base() -> PathBuf {
    match etcetera::base_strategy::Xdg::new() {
        Ok(strategy) => {
            default_state_base_from(strategy.state_dir().as_deref(), Some(strategy.home_dir()))
        }
        Err(_) => PathBuf::from(".local/state/navrust"),
    }
}

/// Home directory from etcetera's XDG strategy (fallback `.`).
pub fn home_dir() -> PathBuf {
    etcetera::base_strategy::Xdg::new()
        .map(|strategy| strategy.home_dir().to_path_buf())
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Pure tilde expansion used by `expand_tilde`.
pub fn expand_tilde_with_home(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    expand_tilde_with_home(raw, &home_dir())
}

pub fn state_dir_for(root: &Path) -> PathBuf {
    default_state_base().join(root_hash(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_name_is_derived_from_root_hash() {
        let root = Path::new("/workspace/example");
        let p = socket_path_with_env(root, None);
        let s = p.to_string_lossy().to_string();
        assert!(s.starts_with("/tmp/navrust-") && s.ends_with(".sock"));
        let hexpart = &s["/tmp/navrust-".len()..s.len() - 5];
        assert_eq!(hexpart.len(), 16);
        assert!(hexpart.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(hexpart, &root_hash(root));
        // deterministic
        assert_eq!(
            socket_path_with_env(root, None),
            socket_path_with_env(root, None)
        );
        // different root -> different socket
        assert_ne!(
            socket_path_with_env(root, None),
            socket_path_with_env(Path::new("/tmp/other"), None)
        );
        // env override
        assert_eq!(
            socket_path_with_env(root, Some("/tmp/custom.sock")),
            PathBuf::from("/tmp/custom.sock")
        );
        assert_eq!(
            socket_path_with_env(root, Some("  ")),
            socket_path_with_env(root, None)
        );
    }

    #[test]
    fn xdg_state_base_and_tilde_expansion_helpers() {
        assert_eq!(
            default_state_base_from(
                Some(Path::new("/tmp/xdg-state")),
                Some(Path::new("/home/example"))
            ),
            PathBuf::from("/tmp/xdg-state/navrust")
        );
        assert_eq!(
            default_state_base_from(None, Some(Path::new("/home/example"))),
            PathBuf::from("/home/example/.local/state/navrust")
        );
        assert_eq!(
            default_state_base_from(Some(Path::new("")), Some(Path::new("/home/example"))),
            PathBuf::from("/home/example/.local/state/navrust")
        );
        assert_eq!(
            expand_tilde_with_home("~", Path::new("/home/example")),
            PathBuf::from("/home/example")
        );
        assert_eq!(
            expand_tilde_with_home("~/logs", Path::new("/home/example")),
            PathBuf::from("/home/example/logs")
        );
        assert_eq!(
            expand_tilde_with_home("/abs/logs", Path::new("/home/example")),
            PathBuf::from("/abs/logs")
        );
        assert_eq!(
            expand_tilde_with_home("rel/logs", Path::new("/home/example")),
            PathBuf::from("rel/logs")
        );
    }

    #[test]
    fn file_uri_percent_encodes_spaces_and_hash() {
        assert_eq!(
            path_to_file_uri(Path::new("/tmp/a b#c.rs")),
            "file:///tmp/a%20b%23c.rs"
        );
    }
}
