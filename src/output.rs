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
}
