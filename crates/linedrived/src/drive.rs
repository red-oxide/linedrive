// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! The optical drive itself: whether it holds a disc, and its tray.

use std::{
    fs::{File, OpenOptions},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

// linux/cdrom.h
const CDROMEJECT: libc::Ioctl = 0x5309;
const CDROM_DRIVE_STATUS: libc::Ioctl = 0x5326;
const CDROM_LOCKDOOR: libc::Ioctl = 0x5329;
const CDSL_CURRENT: libc::c_int = libc::c_int::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tray {
    /// No disc, or the tray is open.
    Empty,
    Loading,
    Disc,
}

pub trait Drive: Send {
    fn path(&self) -> &Path;
    fn tray(&self) -> Result<Tray>;
    fn eject(&self) -> Result<()>;
}

pub struct Optical(pub PathBuf);

impl Optical {
    /// Opening non-blocking works without a disc and doesn't pull the tray in.
    fn open(&self) -> Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.0)
            .with_context(|| format!("opening {}", self.0.display()))
    }
}

fn ioctl(file: &File, request: libc::Ioctl, argument: libc::c_int) -> std::io::Result<libc::c_int> {
    // SAFETY: the CD-ROM requests used here take an integer, not a pointer,
    // and `file` keeps the descriptor open for the call.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), request, argument) };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

impl Drive for Optical {
    fn path(&self) -> &Path {
        &self.0
    }

    fn tray(&self) -> Result<Tray> {
        let status = ioctl(&self.open()?, CDROM_DRIVE_STATUS, CDSL_CURRENT)
            .with_context(|| format!("asking {} for its status", self.0.display()))?;
        Ok(match status {
            4 => Tray::Disc,
            3 => Tray::Loading,
            _ => Tray::Empty,
        })
    }

    fn eject(&self) -> Result<()> {
        let file = self.open()?;
        // MakeMKV can leave the tray locked.
        _ = ioctl(&file, CDROM_LOCKDOOR, 0);
        ioctl(&file, CDROMEJECT, 0)
            .with_context(|| format!("ejecting {}", self.0.display()))
            .map(drop)
    }
}
