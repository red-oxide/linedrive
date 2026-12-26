// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Jobs and logs on disk: `jobs/<id>.json` and `logs/<id>.log`.

use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use linedrive_api::Job;
use tracing::warn;

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        for sub in ["jobs", "logs"] {
            let path = dir.join(sub);
            fs::create_dir_all(&path).with_context(|| format!("making {}", path.display()))?;
        }
        Ok(Self { dir: dir.into() })
    }

    fn job_path(&self, id: u32) -> PathBuf {
        self.dir.join(format!("jobs/{id}.json"))
    }

    pub fn log_path(&self, id: u32) -> PathBuf {
        self.dir.join(format!("logs/{id}.log"))
    }

    /// Every saved job. One that can't be read is skipped, not deleted.
    pub fn load(&self) -> Result<Vec<Job>> {
        let mut jobs = Vec::new();
        for entry in fs::read_dir(self.dir.join("jobs"))? {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let job = fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(|text| Ok(serde_json::from_slice(&text)?));
            match job {
                Ok(job) => jobs.push(job),
                Err(e) => warn!("skipping {}: {e:#}", path.display()),
            }
        }
        Ok(jobs)
    }

    /// Replaces the job's file in one step, so a crash leaves the old one or
    /// the new one.
    pub fn save(&self, job: &Job) -> Result<()> {
        let path = self.job_path(job.id);
        let new = path.with_extension("new");
        let mut file = File::create(&new)?;
        file.write_all(&serde_json::to_vec_pretty(job)?)?;
        file.sync_all()?;
        fs::rename(&new, &path)
            // The rename itself is only on disk once its folder is.
            .and_then(|()| File::open(self.dir.join("jobs"))?.sync_all())
            .with_context(|| format!("saving {}", path.display()))
    }

    pub fn remove(&self, id: u32) -> Result<()> {
        for path in [self.job_path(id), self.log_path(id)] {
            match fs::remove_file(&path) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing {}", path.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn log(&self, id: u32) -> Result<File> {
        let path = self.log_path(id);
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))
    }

    /// The last `lines` lines of a job's log.
    pub fn tail(&self, id: u32, lines: usize) -> Result<String> {
        let text = match fs::read(self.log_path(id)) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(String::new()),
            Err(e) => return Err(e.into()),
        };
        let text = String::from_utf8_lossy(&text);
        let all: Vec<&str> = text.lines().collect();
        Ok(all[all.len().saturating_sub(lines)..].join("\n"))
    }
}
