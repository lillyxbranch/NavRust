use navrust::bench::runner::try_parse_options;
use navrust::{logline, out};
use std::process::exit;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match try_parse_options(&args) {
        Ok(o) => o,
        Err(e) => match e.kind() {
            clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                out!("{e}");
                exit(0);
            }
            _ => {
                logline!("navrust-bench: {e}");
                exit(2);
            }
        },
    };
    match navrust::bench::runner::run_benchmark(&opts) {
        Ok(code) => exit(code),
        Err(e) => {
            logline!("navrust-bench: {e}");
            exit(2);
        }
    }
}
