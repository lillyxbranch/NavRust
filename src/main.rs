use clap::{Args, Parser, Subcommand};
use navrust::config::{init_config, LoadedConfig, CONFIG_ENV, CONFIG_FILE_NAME};
use navrust::core::*;
use navrust::{daemon, gain, logline, mcp, out, outln};
use serde_json::{json, Value};
use std::path::PathBuf;

const USAGE_TEMPLATE: &str = include_str!("../templates/usage.txt");

fn usage() -> String {
    USAGE_TEMPLATE.replace("{version}", env!("CARGO_PKG_VERSION"))
}

#[derive(Parser, Debug)]
#[command(
    name = "navrust",
    version,
    about = "Token-efficient semantic/structural navigation for Rust codebases",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start the daemon in the workspace root
    Serve(ServeArgs),
    /// Manage the detached daemon
    Daemon(DaemonArgs),
    /// Run the stdio MCP frontend
    Mcp,
    /// Call one tool through the daemon
    Call(CallArgs),
    /// Aggregate JSONL logs
    Gain(GainArgs),
    /// Write a commented navrust.toml template
    Init(InitArgs),
    #[command(hide = true)]
    Version,
}

#[derive(Args, Debug, Default)]
struct ServeArgs {
    /// Run the daemon detached in a new session, logging to <state_dir>/daemon.log
    #[arg(long, short = 'd')]
    detach: bool,
}

#[derive(Args, Debug)]
struct DaemonArgs {
    #[command(subcommand)]
    command: DaemonCommands,
}

#[derive(Subcommand, Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonCommands {
    /// Start the daemon detached
    Start,
    /// Stop the detached daemon using its pid file
    Stop,
    /// Probe the daemon socket handshake and print status
    Status,
}

#[derive(Args, Debug, Default)]
struct CallArgs {
    #[arg(value_name = "ARGS", num_args = 0..)]
    args: Vec<String>,
}

#[derive(Args, Debug, Default)]
struct InitArgs {
    #[arg(long)]
    force: bool,
}

#[derive(Args, Debug, Default)]
struct GainArgs {
    #[arg(long)]
    since: Option<String>,
    #[arg(long, default_value = "text")]
    format: String,
}

fn main() {
    let code = run_from_env();
    std::process::exit(code);
}

fn run_from_env() -> i32 {
    match Cli::try_parse() {
        Ok(cli) => dispatch(cli),
        Err(e) => report_clap_error(e),
    }
}

fn report_clap_error(e: clap::Error) -> i32 {
    use clap::error::ErrorKind;
    match e.kind() {
        ErrorKind::DisplayHelp => {
            out!("{}", usage());
            0
        }
        ErrorKind::DisplayVersion => {
            outln!("navrust {}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            logline!("{e}\n{}", usage());
            2
        }
    }
}

fn dispatch(cli: Cli) -> i32 {
    match cli.command {
        None => {
            out!("{}", usage());
            0
        }
        Some(Commands::Serve(args)) => {
            let root = resolve_root();
            if args.detach {
                daemon::start_detached_with_root(root)
            } else {
                daemon::serve_with_root(root)
            }
        }
        Some(Commands::Daemon(args)) => {
            let root = resolve_root();
            match args.command {
                DaemonCommands::Start => daemon::start_detached_with_root(root),
                DaemonCommands::Stop => daemon::stop_with_root(root),
                DaemonCommands::Status => daemon::status_with_root(root),
            }
        }
        Some(Commands::Mcp) => mcp::run_mcp_with_root(resolve_root()),
        Some(Commands::Call(call)) => run_call(&call.args),
        Some(Commands::Gain(gain_args)) => run_gain_cli(&gain_args, resolve_root()),
        Some(Commands::Init(init_args)) => run_init(&init_args, resolve_root()),
        Some(Commands::Version) => {
            outln!("navrust {}", env!("CARGO_PKG_VERSION"));
            0
        }
    }
}

fn parse_call_request(rest: &[String]) -> Result<(String, Value), NavError> {
    if rest.is_empty() {
        return Err(NavError::invalid_args("call requires a tool name"));
    }
    if rest.len() > 2 {
        return Err(NavError::invalid_args(format!(
            "call accepts at most 2 arguments: <tool> '<json-args>' (got {})",
            rest.len()
        )));
    }
    let tool = rest[0].clone();
    let args_val: Value = if rest.len() == 2 {
        match serde_json::from_str::<Value>(&rest[1]) {
            Ok(v) => v,
            Err(e) => return Err(NavError::invalid_args(format!("invalid JSON args: {e}"))),
        }
    } else {
        json!({})
    };
    if !args_val.is_object() {
        return Err(NavError::invalid_args("args must be a JSON object"));
    }
    Ok((tool, args_val))
}

fn run_call(rest: &[String]) -> i32 {
    let (tool, args_val) = match parse_call_request(rest) {
        Ok(v) => v,
        Err(e) => {
            logline!(
                "{}",
                serde_json::to_string(&e.to_value()).unwrap_or_default()
            );
            return 2;
        }
    };
    let root: PathBuf = resolve_root();
    if let Err(e) = LoadedConfig::load_with_workspace_root(&root) {
        logline!("{e}");
        return 1;
    }
    let socket = socket_path_for(&root);
    match daemon::daemon_call(&root, &socket, &tool, &args_val) {
        Ok(text) => {
            out!("{}", text);
            if !text.ends_with('\n') {
                outln!();
            }
            0
        }
        Err(e) => {
            logline!(
                "{}",
                serde_json::to_string(&e.to_value()).unwrap_or_default()
            );
            1
        }
    }
}

fn run_init(args: &InitArgs, root: PathBuf) -> i32 {
    match init_config(&root, args.force) {
        Ok(path) => {
            outln!("wrote {}", path.display());
            outln!(
                "next: review {} (defaults are ready), then start `navrust serve` in {}",
                path.display(),
                root.display()
            );
            outln!(
                "restart the daemon and MCP frontend after editing {CONFIG_FILE_NAME} (override path with {CONFIG_ENV})"
            );
            0
        }
        Err(e) => {
            logline!("{e}");
            1
        }
    }
}

fn run_gain_cli(args: &GainArgs, root: PathBuf) -> i32 {
    if args.format != "json" && args.format != "text" {
        logline!(
            "{}",
            serde_json::to_string(
                &NavError::invalid_args(format!("unknown format '{}'", args.format)).to_value()
            )
            .unwrap_or_default()
        );
        return 2;
    }
    gain::run_gain_with_root(root, args.since.as_deref(), &args.format)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("navrust").chain(args.iter().copied()))
    }

    #[test]
    fn clap_parses_every_subcommand() {
        match parse(&["serve"]).unwrap().command {
            Some(Commands::Serve(args)) => assert!(!args.detach),
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["serve", "--detach"]).unwrap().command {
            Some(Commands::Serve(args)) => assert!(args.detach),
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["serve", "-d"]).unwrap().command {
            Some(Commands::Serve(args)) => assert!(args.detach),
            other => panic!("unexpected {other:?}"),
        }
        for (args, expected) in [
            (vec!["daemon", "start"], DaemonCommands::Start),
            (vec!["daemon", "stop"], DaemonCommands::Stop),
            (vec!["daemon", "status"], DaemonCommands::Status),
        ] {
            match parse(&args).unwrap().command {
                Some(Commands::Daemon(da)) => assert_eq!(da.command, expected),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(matches!(
            parse(&["mcp"]).unwrap().command,
            Some(Commands::Mcp)
        ));
        assert!(parse(&[]).unwrap().command.is_none());
        assert!(matches!(
            parse(&["version"]).unwrap().command,
            Some(Commands::Version)
        ));
        let init = parse(&["init", "--force"]).unwrap();
        match init.command {
            Some(Commands::Init(args)) => assert!(args.force),
            other => panic!("unexpected {other:?}"),
        }
        let gain = parse(&["gain", "--since=1h30m", "--format", "json"]).unwrap();
        match gain.command {
            Some(Commands::Gain(args)) => {
                assert_eq!(args.since.as_deref(), Some("1h30m"));
                assert_eq!(args.format, "json");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn clap_help_has_no_side_effects_and_is_display_help() {
        for args in [
            vec!["--help"],
            vec!["-h"],
            vec!["serve", "--help"],
            vec!["serve", "-h"],
            vec!["mcp", "--help"],
            vec!["call", "--help"],
            vec!["init", "--help"],
            vec!["gain", "--help"],
        ] {
            let err = parse(&args).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::DisplayHelp, "{args:?}: {err}");
        }
        let usage_text = usage();
        assert!(usage_text.contains("USAGE:"));
        assert!(usage_text.contains("navrust serve"));
        assert!(usage_text.contains("navrust init [--force]"));
        assert!(usage_text.contains("TOOLS:"));
        assert!(usage_text.contains("ENV:"));
        assert!(usage_text.contains("CONFIG:"));
        assert!(usage_text.contains("Logs:"));
        assert!(usage_text.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn clap_rejects_unknown_arguments_and_help_still_matches_usage() {
        for args in [
            vec!["serve", "--bogus"],
            vec!["mcp", "--bogus"],
            vec!["init", "--bogus"],
            vec!["gain", "--session", "x"],
            vec!["--bogus"],
        ] {
            let err = parse(&args).unwrap_err();
            assert_ne!(err.kind(), ErrorKind::DisplayHelp, "{args:?}");
            assert!(
                err.to_string().contains("--bogus")
                    || err.to_string().contains("--session")
                    || err.to_string().contains("unexpected"),
                "{args:?}: {err}"
            );
        }
        let err = parse(&["--version"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayVersion);
        assert!(err.to_string().contains(env!("CARGO_PKG_VERSION")));
        let err = parse(&["-V"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayVersion);
        assert!(err.to_string().contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn call_args_validate_after_clap_parsing() {
        let parsed = parse(&["call", "outline"]).unwrap();
        let Some(Commands::Call(call)) = parsed.command else {
            panic!("expected call")
        };
        let (tool, args) = parse_call_request(&call.args).unwrap();
        assert_eq!(tool, "outline");
        assert_eq!(args, json!({}));
        let parsed = parse(&["call", "outline", "{\"path\":\"src/lib.rs\"}"]).unwrap();
        let Some(Commands::Call(call)) = parsed.command else {
            panic!("expected call")
        };
        let (tool, args) = parse_call_request(&call.args).unwrap();
        assert_eq!(tool, "outline");
        assert_eq!(args, json!({"path": "src/lib.rs"}));

        let parsed = parse(&["call", "outline", "{}", "extra"]).unwrap();
        let Some(Commands::Call(call)) = parsed.command else {
            panic!("expected call")
        };
        let err = parse_call_request(&call.args).unwrap_err();
        assert_eq!(err.code, CODE_INVALID_ARGS);
        assert!(err.message.contains("at most 2"), "{}", err.message);

        let err = parse_call_request(&[]).unwrap_err();
        assert_eq!(err.message, "call requires a tool name");
        let err = parse_call_request(&["outline".to_string(), "[]".to_string()]).unwrap_err();
        assert_eq!(err.message, "args must be a JSON object");
    }

    #[test]
    fn gain_format_validation_preserves_invalid_args_error() {
        let parsed = parse(&["gain", "--format", "xml"]).unwrap();
        let Some(Commands::Gain(args)) = parsed.command else {
            panic!("expected gain")
        };
        assert_eq!(args.format, "xml");
        assert_ne!(args.format, "json");
        assert_ne!(args.format, "text");
        let err = NavError::invalid_args(format!("unknown format '{}'", args.format));
        assert_eq!(err.code, CODE_INVALID_ARGS);
        assert_eq!(err.message, "unknown format 'xml'");
    }
}
