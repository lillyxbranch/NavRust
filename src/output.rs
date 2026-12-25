//! Non-panicking process output helpers.
//!
//! `logline!` writes to stderr and ignores all write errors (for example a
//! closed stderr pipe). `out!`/`outln!` write to stdout and ignore all write
//! errors (for example a closed pipe from `| head`).

use std::fmt;
use std::io::{self, Write};

/// Write formatted output to `writer`, ignoring all write errors.
pub fn write_fmt_ignoring_errors<W: Write + ?Sized>(writer: &mut W, args: fmt::Arguments<'_>) {
    let _ = writer.write_fmt(args);
}

/// Write formatted output followed by a newline, ignoring all write errors.
pub fn write_line_ignoring_errors<W: Write + ?Sized>(writer: &mut W, args: fmt::Arguments<'_>) {
    let _ = writer.write_fmt(args);
    let _ = writer.write_all(b"\n");
}

/// Write one formatted line to stderr, ignoring all write errors.
pub fn log_line(args: fmt::Arguments<'_>) {
    let stderr = io::stderr();
    let mut lock = stderr.lock();
    write_line_ignoring_errors(&mut lock, args);
    let _ = lock.flush();
}

/// Format a UTC timestamp with microsecond precision, matching racli's UTC
/// timestamp shape: `YYYY-MM-DDTHH:MM:SS.ffffffZ`.
pub fn format_utc_timestamp(now: chrono::DateTime<chrono::Utc>) -> String {
    now.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

fn format_event_line(now: chrono::DateTime<chrono::Utc>, args: fmt::Arguments<'_>) -> String {
    format!("{} {}\n", format_utc_timestamp(now), args)
}

fn write_event_line<W: Write + ?Sized>(
    writer: &mut W,
    now: chrono::DateTime<chrono::Utc>,
    args: fmt::Arguments<'_>,
) {
    let line = format_event_line(now, args);
    let _ = writer.write_all(line.as_bytes());
    let _ = writer.flush();
}

/// Write one UTC-timestamped event line to stderr under one lock, ignoring all
/// write errors (for example a closed stderr pipe).
pub fn log_event(args: fmt::Arguments<'_>) {
    let stderr = io::stderr();
    let mut lock = stderr.lock();
    write_event_line(&mut lock, chrono::Utc::now(), args);
}

fn skip_ansi_sequence(bytes: &[u8], start: usize) -> Option<usize> {
    match *bytes.get(start + 1)? {
        b'[' => {
            let mut i = start + 2;
            while i < bytes.len() {
                if (0x40..=0x7e).contains(&bytes[i]) {
                    return Some(i + 1);
                }
                i += 1;
            }
            None
        }
        b']' => {
            let mut i = start + 2;
            while i < bytes.len() {
                if bytes[i] == 0x07 {
                    return Some(i + 1);
                }
                if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                    return Some(i + 2);
                }
                i += 1;
            }
            None
        }
        _ => None,
    }
}

/// Remove ANSI CSI (`ESC [ ... final 0x40..=0x7E`) and OSC (`ESC ] ... BEL`
/// or `ESC \\`) escape sequences, leaving all other text intact.
pub fn strip_ansi_escapes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if let Some(next) = skip_ansi_sequence(bytes, i) {
                i = next;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

/// Write formatted text to stdout without adding a newline, ignoring errors.
pub fn write_stdout(args: fmt::Arguments<'_>) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    write_fmt_ignoring_errors(&mut lock, args);
    let _ = lock.flush();
}

/// Write one formatted line to stdout, ignoring errors.
pub fn write_stdout_line(args: fmt::Arguments<'_>) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    write_line_ignoring_errors(&mut lock, args);
    let _ = lock.flush();
}

#[macro_export]
macro_rules! logline {
    () => {
        $crate::output::log_line(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::output::log_line(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! event_log {
    () => {
        $crate::output::log_event(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::output::log_event(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! out {
    () => {
        $crate::output::write_stdout(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::output::write_stdout(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! outln {
    () => {
        $crate::output::write_stdout_line(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::output::write_stdout_line(format_args!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};

    struct BrokenPipeWriter;
    impl Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
    }

    #[test]
    fn writing_to_broken_pipe_returns_normally() {
        let mut writer = BrokenPipeWriter;
        write_fmt_ignoring_errors(&mut writer, format_args!("message {}", 1));
        write_line_ignoring_errors(&mut writer, format_args!("message {}", 2));
    }

    #[test]
    fn writing_preserves_exact_bytes() {
        let mut buf: Vec<u8> = Vec::new();
        write_fmt_ignoring_errors(&mut buf, format_args!("no newline"));
        assert_eq!(buf, b"no newline");
        let mut line: Vec<u8> = Vec::new();
        write_line_ignoring_errors(&mut line, format_args!("hello {}", "world"));
        assert_eq!(line, b"hello world\n");
    }

    #[test]
    fn format_utc_timestamp_uses_utc_microseconds() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-25T03:50:07.431350Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(format_utc_timestamp(now), "2026-12-25T03:50:07.431350Z");
    }

    #[test]
    fn event_log_writes_exact_timestamped_bytes() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-25T03:50:07.431350Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut buf: Vec<u8> = Vec::new();
        write_event_line(&mut buf, now, format_args!("hello {}", "world"));
        assert_eq!(buf, b"2026-12-25T03:50:07.431350Z hello world\n");
    }

    #[test]
    fn event_log_ignores_broken_pipe() {
        let now = chrono::Utc::now();
        let mut writer = BrokenPipeWriter;
        write_event_line(&mut writer, now, format_args!("ignored"));
    }

    #[test]
    fn strip_ansi_escapes_handles_csi_osc_and_plain_text() {
        assert_eq!(strip_ansi_escapes("\x1b[2mhello\x1b[0m"), "hello");
        assert_eq!(
            strip_ansi_escapes("\x1b[32m INFO\x1b[0m racli"),
            " INFO racli"
        );
        assert_eq!(
            strip_ansi_escapes("\x1b]8;;https://example.com\x07link\x1b]8;;\x07"),
            "link"
        );
        assert_eq!(
            strip_ansi_escapes("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\"),
            "link"
        );
        assert_eq!(strip_ansi_escapes("plain text"), "plain text");
        assert_eq!(strip_ansi_escapes("a\x1b[31mb\x1b[0mc"), "abc");
    }
}
