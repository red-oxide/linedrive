// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! linedrived watches optical drives. For each disc it works out what's on
//! it, waits for someone to approve that, then rips, encodes and files it.

use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use sd_notify::NotifyState;
use tracing_subscriber::EnvFilter;

mod config;
mod daemon;
mod dialogue;
mod discdb;
mod drive;
mod guess;
mod library;
mod lookup;
mod makemkv;
mod names;
mod notify;
mod omdb;
mod process;
mod server;
mod store;
mod subtitles;
mod tmdb;

use config::Config;
use daemon::Daemon;

#[derive(Parser)]
#[command(version, about = "Rips, encodes and files discs")]
struct Args {
    /// Configuration file (TOML).
    #[arg(short, long, default_value = "/etc/linedrive.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Option<Subcommands>,
}

#[derive(Subcommand)]
enum Subcommands {
    /// Print an index of known discs, from a checkout of
    /// <https://github.com/TheDiscDb/data>.
    Index { checkout: PathBuf },
    /// Check the configuration, and show how files will be named.
    Check,
}

/// Puts the key in MakeMKV's settings, leaving its other settings alone.
fn write_makemkv_key(home: &Path, key: &str) -> Result<()> {
    let folder = home.join(".MakeMKV");
    fs::create_dir_all(&folder)?;
    let path = folder.join("settings.conf");
    let old = fs::read_to_string(&path).unwrap_or_default();
    let mut text: String = old
        .lines()
        .filter(|l| !l.trim_start().starts_with("app_Key"))
        .map(|l| format!("{l}\n"))
        .collect();
    text += &format!("app_Key = \"{key}\"\n");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(text.as_bytes())?;
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Some(Subcommands::Index { checkout }) => {
            print!("{}", discdb::build(&checkout)?);
            return Ok(());
        }
        Some(Subcommands::Check) => {
            let config = Config::load(&args.config)?;
            for name in library::examples(&config.names) {
                println!("{name}");
            }
            return Ok(());
        }
        None => {}
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "linedrived=info".into()),
        )
        // The journal adds its own.
        .without_time()
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();

    let config = Config::load(&args.config)?;
    if let Some(file) = &config.makemkv.key_file {
        let home = std::env::var_os("HOME").context("HOME isn't set")?;
        write_makemkv_key(Path::new(&home), &config::read_secret(file)?)?;
    }
    let listener = server::listen(&config.socket)?;
    let drives = config
        .drives
        .iter()
        .map(|path| Box::new(drive::Optical(path.clone())) as Box<dyn drive::Drive>)
        .collect();
    let daemon = Daemon::new(config, Duration::from_secs(2))?;
    daemon.start(drives);
    // Does nothing when systemd didn't start it.
    _ = sd_notify::notify(&[NotifyState::Ready]);
    server::serve(&daemon, &listener);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_replaces_only_the_key() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".MakeMKV/settings.conf");
        write_makemkv_key(home.path(), "T-one").unwrap();
        fs::write(
            &path,
            "app_Key = \"T-one\"\ndvd_MinimumTitleLength = \"60\"\n",
        )
        .unwrap();
        write_makemkv_key(home.path(), "T-two").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "dvd_MinimumTitleLength = \"60\"\napp_Key = \"T-two\"\n"
        );
    }
}
