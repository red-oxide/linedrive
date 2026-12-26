// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Runs the tools: line by line, stoppable, and stopped if they hang.

use std::{
    fs::File,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use linedrive_api::Staged;

/// How often a running tool is checked on.
const TICK: Duration = Duration::from_millis(250);
/// How long a tool gets to stop by itself.
const GRACE: Duration = Duration::from_secs(5);

/// The error for work that was stopped on request.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Sends `source` to `lines`, split at newlines and at the carriage returns
/// progress bars use.
fn split_lines(mut source: impl Read, lines: &mpsc::Sender<String>) {
    let mut buffer = [0; 8192];
    let mut line = Vec::new();
    while let Ok(n @ 1..) = source.read(&mut buffer) {
        for &byte in &buffer[..n] {
            if byte == b'\n' || byte == b'\r' {
                if !line.is_empty()
                    && lines
                        .send(String::from_utf8_lossy(&line).into_owned())
                        .is_err()
                {
                    return;
                }
                line.clear();
            } else {
                line.push(byte);
            }
        }
    }
    if !line.is_empty() {
        _ = lines.send(String::from_utf8_lossy(&line).into_owned());
    }
}

/// Stops a tool and everything it started.
fn stop(child: &mut Child) {
    let group = -(child.id() as libc::pid_t);
    // SAFETY: kill() takes no pointers. The child leads its own process
    // group (process_group(0)) and hasn't been waited for, so its id can't
    // belong to anything else.
    unsafe { libc::kill(group, libc::SIGTERM) };
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: as above; try_wait found it still running.
    unsafe { libc::kill(group, libc::SIGKILL) };
    _ = child.wait();
}

/// Runs `command`, giving every line it prints to `on_line`, which returns
/// whether to log it. Fails if it's cancelled, or silent for `stall`.
pub fn run(
    command: &mut Command,
    log: &mut File,
    stall: Duration,
    cancelled: &dyn Fn() -> bool,
    mut on_line: impl FnMut(&str) -> bool,
) -> Result<ExitStatus> {
    let name = Path::new(command.get_program())
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    writeln!(log, "$ {command:?}")?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| format!("starting {name}"))?;
    let (sender, lines) = mpsc::channel();
    let stdout = child.stdout.take().context("no stdout")?;
    let stderr = child.stderr.take().context("no stderr")?;
    let other = sender.clone();
    thread::spawn(move || split_lines(stdout, &sender));
    thread::spawn(move || split_lines(stderr, &other));

    let mut heard = Instant::now();
    loop {
        match lines.recv_timeout(TICK) {
            Ok(line) => {
                heard = Instant::now();
                if on_line(&line) {
                    writeln!(log, "{line}")?;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if cancelled() {
            stop(&mut child);
            return Err(Cancelled.into());
        }
        if heard.elapsed() > stall {
            stop(&mut child);
            bail!(
                "{name} hung: it printed nothing for {} minutes, so it was stopped",
                stall.as_secs() / 60
            );
        }
    }
    let status = child.wait()?;
    writeln!(log, "[{name}: {status}]")?;
    Ok(status)
}

/// A media file's length in seconds, from ffprobe.
pub fn duration(ffprobe: &Path, file: &Path) -> Result<f64> {
    let out = Command::new(ffprobe)
        .args(["-v", "error", "-show_entries", "format=duration"])
        .args(["-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(file)
        .output()
        .with_context(|| format!("starting {}", ffprobe.display()))?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .with_context(|| {
            format!(
                "{} isn't a playable file: {}",
                file.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )
        })
}

/// Checks a finished file is as long as its title. Tools have been seen to
/// stop early and still report success.
pub fn check_length(ffprobe: &Path, file: &Path, seconds: u32) -> Result<()> {
    let actual = duration(ffprobe, file)?;
    let expected = f64::from(seconds);
    if (actual - expected).abs() > (expected * 0.01).max(5.0) {
        bail!(
            "came out {} long but should be {}",
            linedrive_api::clock(actual as u64),
            linedrive_api::clock(seconds.into())
        );
    }
    Ok(())
}

/// Makes sure a finished file is on the disk itself, and not only in memory,
/// before anything is recorded about it.
pub fn settle(path: &Path) -> Result<Staged> {
    let sync = || -> std::io::Result<u64> {
        let file = File::open(path)?;
        file.sync_all()?;
        if let Some(folder) = path.parent() {
            File::open(folder)?.sync_all()?;
        }
        Ok(file.metadata()?.len())
    };
    let bytes = sync().with_context(|| format!("saving {}", path.display()))?;
    Ok(Staged {
        path: path.to_owned(),
        bytes,
    })
}

/// Whether a file is still there, at the size it was finished with.
pub fn is_whole(file: &Staged) -> bool {
    std::fs::metadata(&file.path).is_ok_and(|m| m.is_file() && m.len() == file.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str, stall: Duration, cancelled: bool) -> (Result<ExitStatus>, Vec<String>) {
        let mut seen = Vec::new();
        let result = run(
            Command::new("sh").args(["-c", script]),
            &mut tempfile::tempfile().unwrap(),
            stall,
            &|| cancelled,
            |line| {
                seen.push(line.to_owned());
                true
            },
        );
        (result, seen)
    }

    #[test]
    fn reads_lines_and_progress() {
        let (result, seen) = sh(
            "printf 'a\\rb\\n\\nc'; exit 3",
            Duration::from_secs(9),
            false,
        );
        assert_eq!(result.unwrap().code(), Some(3));
        assert_eq!(seen, ["a", "b", "c"]);
    }

    #[test]
    fn a_silent_tool_and_its_children_are_stopped() {
        let start = Instant::now();
        let (result, _) = sh("sleep 60 & sleep 60", Duration::from_millis(400), false);
        assert!(result.unwrap_err().to_string().contains("sh hung"));
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn cancelling_stops_it() {
        let (result, _) = sh("sleep 60", Duration::from_secs(60), true);
        assert!(result.unwrap_err().is::<Cancelled>());
    }
}
