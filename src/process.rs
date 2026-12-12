//! Bounded external-process execution.
//!
//! The file manager shells out to a handful of converters/extractors
//! (heif-convert, ImageMagick, ffmpeg, unrar/7z/bsdtar) on user files.
//! Those processes are untrusted inputs, so every invocation here runs
//! with a wall-clock timeout and with stdout/stderr capped in memory:
//! output beyond the cap is discarded (the process keeps running until
//! it exits or times out, but we never buffer unbounded data).
//!
//! Every *parsing* helper (thumbnail converters, archive extractors)
//! goes through here. The only unbounded spawns in the crate are
//! user-initiated interactive launches (terminal emulators, editors,
//! opened applications via spawn_reaping/GLib), which by design run
//! until the user closes them and receive argv arrays, never a shell
//! string. The pure-Rust 7z decoder (sevenz-rust) parses untrusted
//! input in-process, so its extraction is additionally bounded by the
//! archive size/count/ratio limits and staging tree audit.

use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
pub const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_CAPTURED_OUTPUT: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

fn drain_capped<R: Read + Send + 'static>(mut reader: R, cap: usize) -> (Vec<u8>, bool) {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut truncated = false;
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() < cap {
                        let take = (cap - buf.len()).min(n);
                        buf.extend_from_slice(&chunk[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
        (buf, truncated)
    })
    .join()
    .unwrap_or_default()
}

/// Run `command` to completion with a timeout, capturing at most `cap`
/// bytes of each output stream. On timeout the child is killed and an
/// `ErrorKind::TimedOut` error is returned.
pub fn run_bounded(command: &mut Command, timeout: Duration, cap: usize) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child: Child = command.spawn()?;
    let stdout_thread = thread::spawn({
        let reader = child.stdout.take().expect("stdout was piped");
        move || drain_capped(reader, cap)
    });
    let stderr_thread = thread::spawn({
        let reader = child.stderr.take().expect("stderr was piped");
        move || drain_capped(reader, cap)
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("external command timed out after {timeout:?}"),
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    let (stdout, stdout_truncated) = stdout_thread.join().unwrap_or_default();
    let (stderr, stderr_truncated) = stderr_thread.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
}

/// Convenience: run a program with `args` exactly like
/// [`run_bounded`] but with the default timeout and output cap.
pub fn run_program(program: &str, args: &[std::ffi::OsString]) -> io::Result<Output> {
    let mut command = Command::new(program);
    command.args(args);
    run_bounded(&mut command, DEFAULT_TIMEOUT, MAX_CAPTURED_OUTPUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_small_output() {
        let out = run_program("printf", &["hello".into()]).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hello");
    }

    #[test]
    fn times_out_and_kills_long_running_child() {
        let mut command = Command::new("sleep");
        command.arg("5");
        let started = Instant::now();
        let err = run_bounded(&mut command, Duration::from_millis(200), 1024).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
