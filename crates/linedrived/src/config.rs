// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! The daemon's configuration file (TOML).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use linedrive_api::{DEFAULT_SOCKET, DiscKind};
use serde::Deserialize;

use crate::names::Names;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_socket")]
    pub socket: PathBuf,
    /// Jobs and logs.
    pub state_dir: PathBuf,
    /// Rips and encodes in progress. Needs room for a whole disc or two.
    pub staging_dir: PathBuf,
    #[serde(default = "default_drives")]
    pub drives: Vec<PathBuf>,
    /// Titles shorter than this aren't listed.
    #[serde(default = "default_min_title_seconds")]
    pub min_title_seconds: u32,
    /// A tool that prints nothing for this long is stopped.
    #[serde(default = "default_stall_minutes")]
    pub stall_minutes: u64,
    /// Open the tray once a disc is ripped.
    #[serde(default = "yes")]
    pub eject: bool,
    /// An index of known discs, written by `linedrived index`.
    pub disc_index: Option<PathBuf>,
    pub library: Library,
    #[serde(default)]
    pub names: Names,
    #[serde(default)]
    pub tools: Tools,
    #[serde(default)]
    pub makemkv: MakeMkv,
    #[serde(default)]
    pub encode: Encode,
    /// Where to look names up, if there's a key for both.
    pub lookup: Option<Service>,
    #[serde(default)]
    pub tmdb: Tmdb,
    #[serde(default)]
    pub omdb: Omdb,
    /// Checks guessed episode numbers by listening. Off without this.
    pub listen: Option<Listen>,
    pub ntfy: Option<Ntfy>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub movies: PathBuf,
    pub shows: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Tools {
    pub makemkvcon: PathBuf,
    pub handbrake: PathBuf,
    pub ffprobe: PathBuf,
    /// These two are only needed for `[listen]`.
    pub ffmpeg: PathBuf,
    pub whisper: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            makemkvcon: "makemkvcon".into(),
            handbrake: "HandBrakeCLI".into(),
            ffprobe: "ffprobe".into(),
            ffmpeg: "ffmpeg".into(),
            whisper: "whisper-cli".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MakeMkv {
    /// File holding the registration or beta key.
    pub key_file: Option<PathBuf>,
}

/// HandBrakeCLI arguments per kind of disc. An empty list keeps MakeMKV's
/// lossless copy.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Encode {
    pub dvd: Vec<String>,
    pub bluray: Vec<String>,
    pub uhd: Vec<String>,
}

impl Default for Encode {
    fn default() -> Self {
        let args = |quality: &str| {
            [
                "--encoder",
                "svt_av1_10bit",
                "--quality",
                quality,
                "--all-audio",
                "--aencoder",
                "copy",
                "--audio-fallback",
                "opus",
                "--all-subtitles",
                "--markers",
            ]
            .map(str::to_owned)
            .to_vec()
        };
        Self {
            dvd: args("28"),
            bluray: args("28"),
            uhd: vec![],
        }
    }
}

impl Encode {
    pub fn args(&self, kind: DiscKind) -> &[String] {
        match kind {
            DiscKind::Dvd => &self.dvd,
            DiscKind::Bluray => &self.bluray,
            DiscKind::Uhd => &self.uhd,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Tmdb,
    Omdb,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Omdb {
    /// File holding an OMDb API key.
    pub key_file: Option<PathBuf>,
    pub url: String,
}

impl Default for Omdb {
    fn default() -> Self {
        Self {
            key_file: None,
            url: "https://www.omdbapi.com/".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Tmdb {
    /// File holding a TMDb API key or read access token.
    pub key_file: Option<PathBuf>,
    pub language: String,
    pub url: String,
}

impl Default for Tmdb {
    fn default() -> Self {
        Self {
            key_file: None,
            language: "en-US".into(),
            url: "https://api.themoviedb.org/3".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listen {
    /// A whisper.cpp model, e.g. `ggml-base.en.bin`.
    pub model: PathBuf,
    /// Two letters, as whisper and OpenSubtitles have it.
    #[serde(default = "english")]
    pub language: String,
    /// Where to get subtitles to compare with. Without it, only those already
    /// in the state folder's `subtitles` are used.
    pub opensubtitles: Option<OpenSubtitles>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenSubtitles {
    /// File holding an API key.
    pub key_file: PathBuf,
    pub username: Option<String>,
    /// File holding the password.
    pub password_file: Option<PathBuf>,
    #[serde(default = "opensubtitles_url")]
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ntfy {
    /// The topic's URL, e.g. `https://ntfy.example.org/discs`.
    pub url: String,
    pub token_file: Option<PathBuf>,
}

fn english() -> String {
    "en".into()
}

fn opensubtitles_url() -> String {
    "https://api.opensubtitles.com/api/v1".into()
}

fn default_socket() -> PathBuf {
    DEFAULT_SOCKET.into()
}

fn default_drives() -> Vec<PathBuf> {
    vec!["/dev/sr0".into()]
}

fn default_min_title_seconds() -> u32 {
    300
}

fn default_stall_minutes() -> u64 {
    15
}

fn yes() -> bool {
    true
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let config: Self =
            toml::from_str(&text).with_context(|| format!("in {}", path.display()))?;
        ensure!(!config.drives.is_empty(), "`drives` lists no drives");
        ensure!(config.stall_minutes > 0, "`stall_minutes` must be over 0");
        Ok(config)
    }
}

/// Reads a secret, without the newline editors add.
pub fn read_secret(path: &Path) -> Result<String> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let secret = text.trim().to_owned();
    ensure!(!secret.is_empty(), "{} is empty", path.display());
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_is_valid() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contrib/linedrive.toml");
        let config = Config::load(Path::new(path)).unwrap();
        assert!(config.encode.args(DiscKind::Uhd).is_empty());
        assert!(!config.encode.args(DiscKind::Dvd).is_empty());
    }

    #[test]
    fn the_examples_names_are_the_defaults() {
        let text = include_str!("../../../contrib/linedrive.toml");
        let names: String = text
            .lines()
            .skip_while(|l| *l != "# [names]")
            .skip(1)
            .map_while(|l| l.strip_prefix("# "))
            .map(|l| format!("{l}\n"))
            .collect();
        let names: Names = toml::from_str(&names).unwrap();
        let default = Names::default();
        assert_eq!(names.movie, default.movie);
        assert_eq!(names.episode, default.episode);
        assert_eq!(names.extra, default.extra);
    }

    #[test]
    fn typos_are_errors() {
        let text = "state_dir='a'\nstaging_dir='b'\nejct=true\n[library]\nmovies='m'\nshows='s'\n";
        assert!(toml::from_str::<Config>(text).is_err());
    }
}
