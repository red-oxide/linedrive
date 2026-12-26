// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Pushes to an ntfy topic, if there is one.

use std::{thread, time::Duration};

use anyhow::Result;
use tracing::{info, warn};

use crate::config::{self, Ntfy};

pub struct Notifier {
    target: Option<(String, Option<String>)>,
}

impl Notifier {
    pub fn new(config: Option<&Ntfy>) -> Result<Self> {
        let target = match config {
            Some(ntfy) => Some((
                ntfy.url.clone(),
                ntfy.token_file
                    .as_deref()
                    .map(config::read_secret)
                    .transpose()?,
            )),
            None => None,
        };
        Ok(Self { target })
    }

    /// Sends in the background: a slow server mustn't hold up a rip.
    pub fn send(&self, title: &str, message: &str) {
        info!("{title}: {message}");
        let Some((url, token)) = self.target.clone() else {
            return;
        };
        // The title goes in a header, which only takes ASCII.
        let body = format!("{title}: {message}");
        thread::spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(20)))
                .build()
                .into();
            let mut request = agent
                .post(&url)
                .header("Title", "linedrive")
                .header("Tags", "cd");
            if let Some(token) = token {
                request = request.header("Authorization", format!("Bearer {token}"));
            }
            if let Err(e) = request.send(&body) {
                warn!("ntfy: {e}");
            }
        });
    }
}
