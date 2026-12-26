// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Answers clients on a Unix socket. Who may connect is up to the socket's
//! group.

use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::Arc,
    thread,
};

use anyhow::{Context, Result, bail};
use linedrive_api::Response;
use tracing::{debug, warn};

use crate::daemon::Daemon;

/// Far more than any request needs.
const MAX_REQUEST: u64 = 64 * 1024;

pub fn listen(path: &Path) -> Result<UnixListener> {
    // One left by a daemon that was killed; not one that still answers.
    if UnixStream::connect(path).is_ok() {
        bail!("linedrived is already running at {}", path.display());
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("replacing {}", path.display()));
        }
        _ => {}
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("listening on {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

pub fn serve(daemon: &Arc<Daemon>, listener: &UnixListener) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let daemon = Arc::clone(daemon);
                thread::spawn(move || {
                    if let Err(e) = converse(&daemon, &stream) {
                        debug!("client: {e:#}");
                    }
                });
            }
            Err(e) => warn!("accepting a client: {e}"),
        }
    }
}

fn converse(daemon: &Daemon, stream: &UnixStream) -> Result<()> {
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.by_ref().take(MAX_REQUEST).read_line(&mut line)? == 0 {
            return Ok(());
        }
        let response = match serde_json::from_str(&line) {
            Ok(request) => daemon.answer(request),
            Err(e) => Response::Error(format!("I can't read that request: {e}")),
        };
        let mut answer = serde_json::to_vec(&response)?;
        answer.push(b'\n');
        (&mut &*stream).write_all(&answer)?;
    }
}
