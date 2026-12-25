//! Run optional format helpers as children owned by the current job.
use std::{
    io,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub fn run(
    command: &mut Command,
    name: &str,
    limit: Duration,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => format!("{name} is not installed or is not on PATH."),
            _ => format!("Couldn’t start {name}: {error}"),
        })?;
    let until = Instant::now() + limit;
    let result = loop {
        if cancelled.load(Ordering::Relaxed) {
            break Err(format!("{name} was cancelled."));
        }
        if Instant::now() >= until {
            break Err(format!("{name} took too long to read the file."));
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("{name} couldn’t read this file ({status}).")),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => break Err(format!("Couldn’t wait for {name}: {error}")),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}
