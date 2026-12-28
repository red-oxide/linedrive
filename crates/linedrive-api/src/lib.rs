// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! What `linedrived` and its clients say to each other: one JSON request per
//! line over a Unix socket, answered by one JSON response per line.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Where the daemon listens unless told otherwise.
pub const DEFAULT_SOCKET: &str = "/run/linedrive/linedrive.sock";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiscKind {
    Dvd,
    Bluray,
    Uhd,
}

impl DiscKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dvd => "DVD",
            Self::Bluray => "Blu-ray",
            Self::Uhd => "4K UHD",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Movie,
    Show,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disc {
    pub kind: DiscKind,
    /// The volume label, e.g. `THE_WIRE_S1_D2`.
    pub label: String,
    /// The disc's own title, when it has one.
    pub name: String,
    /// Identifies this pressing, so a disc put back in picks up its job.
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub number: u16,
    pub name: String,
    pub minutes: Option<u16>,
}

/// What the disc holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Media {
    pub kind: MediaKind,
    pub title: String,
    pub year: Option<u16>,
    pub tmdb: Option<u64>,
    /// Like `tt0113277`.
    #[serde(default)]
    pub imdb: Option<String>,
    /// Shows only.
    pub season: Option<u16>,
    /// The season's episodes, when they're known.
    #[serde(default)]
    pub episodes: Vec<Episode>,
}

impl Media {
    /// `Title (Year)`, as Jellyfin names folders.
    pub fn full_name(&self) -> String {
        match self.year {
            Some(year) => format!("{} ({year})", self.title),
            None => self.title.clone(),
        }
    }
}

/// A search result, from TMDb or OMDb.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub kind: MediaKind,
    pub tmdb: Option<u64>,
    #[serde(default)]
    pub imdb: Option<String>,
    pub title: String,
    pub year: Option<u16>,
    pub overview: String,
}

/// What becomes of one title on the disc.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "as", rename_all = "lowercase")]
pub enum Assignment {
    #[default]
    Skip,
    Movie,
    Episode {
        season: u16,
        number: u16,
        /// The last episode, when one title holds several.
        last: Option<u16>,
    },
    Extra {
        name: String,
    },
}

/// How far a title has got. It's saved after every step, so nothing that
/// finished is done again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleState {
    #[default]
    Pending,
    Ripped,
    Encoded,
    Filed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub stage: Stage,
    pub message: String,
    /// Unix time of an automatic retry, if there will be one.
    pub retry_at: Option<u64>,
}

/// A finished file in the staging folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Staged {
    pub path: PathBuf,
    /// Its size when it was finished, to tell if it's still whole.
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Title {
    /// MakeMKV's title number.
    pub index: u32,
    /// The playlist or title set it comes from, e.g. `00800.mpls`.
    pub source: String,
    pub seconds: u32,
    pub bytes: u64,
    pub chapters: u32,
    pub resolution: String,
    pub audio: Vec<String>,
    pub subtitles: u32,
    /// The segments it plays; two titles with the same ones are duplicates.
    pub segments: String,
    /// What TheDiscDb calls it, e.g. an extra's name.
    #[serde(default)]
    pub known_as: Option<String>,
    pub assignment: Assignment,
    /// Whether the guess behind `assignment` is a confident one.
    pub sure: bool,
    pub state: TitleState,
    pub error: Option<Failure>,
    /// MakeMKV's rip, kept until the title is filed.
    #[serde(default)]
    pub rip: Option<Staged>,
    /// HandBrake's encode of it.
    #[serde(default)]
    pub encode: Option<Staged>,
    /// Where it was filed in the library.
    pub filed: Option<PathBuf>,
    /// What it was to become, if it failed and the job went on without it.
    #[serde(default)]
    pub left_out: Option<Assignment>,
}

impl Title {
    pub fn wanted(&self) -> bool {
        self.assignment != Assignment::Skip
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    /// Waiting for someone to check it.
    Review,
    Approved,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Review,
    Rip,
    Encode,
    /// Listening to the episodes, to tell which is which.
    Match,
    /// Waiting for someone to check what listening found.
    Confirm,
    File,
    Done,
    Cancelled,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Rip => "rip",
            Self::Encode => "encode",
            Self::Match => "match",
            Self::Confirm => "confirm",
            Self::File => "file",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Where checking guessed episode numbers against what's said has got to.
/// Nothing is filed while it's `Waiting` or `Confirm`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    #[default]
    NotNeeded,
    /// To be listened to, once ripped.
    Waiting,
    /// It found something else, or couldn't tell.
    Confirm,
    Settled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: u32,
    /// Unix time.
    pub created: u64,
    pub disc: Disc,
    pub media: Option<Media>,
    /// Things worth checking before approving.
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<Candidate>,
    pub decision: Decision,
    #[serde(default)]
    pub check: Check,
    /// Keep MakeMKV's lossless copy instead of encoding it.
    pub keep_original: bool,
    /// Replace files already in the library.
    #[serde(default)]
    pub replace: bool,
    pub titles: Vec<Title>,
}

impl Job {
    /// The earliest stage any wanted title still has to go through.
    pub fn stage(&self) -> Stage {
        match self.decision {
            Decision::Review => return Stage::Review,
            Decision::Cancelled => return Stage::Cancelled,
            Decision::Approved => {}
        }
        match self.wanted().map(|t| t.state).min() {
            Some(TitleState::Pending) => Stage::Rip,
            Some(_) if self.check == Check::Confirm => Stage::Confirm,
            Some(TitleState::Ripped) => Stage::Encode,
            Some(TitleState::Encoded) if self.check == Check::Waiting => Stage::Match,
            Some(TitleState::Encoded) => Stage::File,
            Some(TitleState::Filed) | None => Stage::Done,
        }
    }

    pub fn wanted(&self) -> impl Iterator<Item = &Title> {
        self.titles.iter().filter(|t| t.wanted())
    }

    pub fn failure(&self) -> Option<&Failure> {
        self.wanted().find_map(|t| t.error.as_ref())
    }

    /// What to call it: the match, or failing that the disc.
    pub fn name(&self) -> String {
        match &self.media {
            Some(m) => match (m.kind, m.season) {
                (MediaKind::Show, Some(s)) => format!("{}, season {s}", m.full_name()),
                _ => m.full_name(),
            },
            None if !self.disc.name.is_empty() => self.disc.name.clone(),
            None => self.disc.label.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "lowercase")]
pub enum DriveState {
    Empty,
    /// The tray is closed and the drive is spinning up.
    Loading,
    Scanning,
    Job {
        id: u32,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drive {
    pub path: PathBuf,
    #[serde(flatten)]
    pub state: DriveState,
}

/// Something running now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub job: u32,
    pub title: u32,
    pub stage: Stage,
    /// 0 to 100.
    pub percent: f32,
    pub eta_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: String,
    pub drives: Vec<Drive>,
    /// Newest first.
    pub jobs: Vec<Job>,
    pub activity: Vec<Activity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    Search {
        kind: MediaKind,
        query: String,
        year: Option<u16>,
    },
    /// Says what a disc is. With an id that the lookup service knows, its
    /// name, year and episodes come from there; without, `title` and `year`
    /// are used as given.
    Identify {
        job: u32,
        kind: MediaKind,
        tmdb: Option<u64>,
        #[serde(default)]
        imdb: Option<String>,
        title: Option<String>,
        year: Option<u16>,
        season: Option<u16>,
        /// The first episode on the disc, if known.
        first_episode: Option<u16>,
    },
    Assign {
        job: u32,
        title: u32,
        assignment: Assignment,
    },
    KeepOriginal {
        job: u32,
        keep: bool,
    },
    /// Starts a job in review; or takes its episode numbers as they are, if
    /// they were being checked.
    Approve {
        job: u32,
        replace: bool,
    },
    Retry {
        job: u32,
        /// Start what failed over from the disc, not from its last good step.
        #[serde(default)]
        rip: bool,
    },
    /// Goes on without a title that failed, or without all that did. A retry
    /// brings them back.
    Skip {
        job: u32,
        title: Option<u32>,
    },
    /// Checks a job's episode numbers by listening once more.
    Listen {
        job: u32,
    },
    Cancel {
        job: u32,
    },
    /// Forgets a finished or cancelled job. Filed files stay.
    Remove {
        job: u32,
    },
    Eject {
        drive: Option<PathBuf>,
    },
    Rescan {
        drive: Option<PathBuf>,
    },
    Log {
        job: u32,
        lines: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", content = "value", rename_all = "snake_case")]
pub enum Response {
    Ok,
    Snapshot(Snapshot),
    Candidates(Vec<Candidate>),
    Log(String),
    Error(String),
}

/// A connection to the daemon, one per request.
#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Sends a request. An error answer becomes an `Err`.
    pub fn send(&self, request: &Request) -> Result<Response> {
        let mut stream = UnixStream::connect(&self.socket).with_context(|| {
            format!(
                "can't reach linedrived at {} (is it running, and are you in its group?)",
                self.socket.display()
            )
        })?;
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        let mut line = serde_json::to_string(request)?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(stream)
            .read_line(&mut answer)
            .context("linedrived didn't answer")?;
        match serde_json::from_str(&answer).context("linedrived sent an answer I can't read")? {
            Response::Error(message) => bail!(message),
            response => Ok(response),
        }
    }

    pub fn status(&self) -> Result<Snapshot> {
        match self.send(&Request::Status)? {
            Response::Snapshot(s) => Ok(s),
            other => bail!("unexpected answer: {other:?}"),
        }
    }
}

/// `1:42:07`, or `42:07` under an hour.
pub fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(state: TitleState, assignment: Assignment) -> Title {
        Title {
            index: 0,
            source: String::new(),
            seconds: 0,
            bytes: 0,
            chapters: 0,
            resolution: String::new(),
            audio: vec![],
            subtitles: 0,
            segments: String::new(),
            known_as: None,
            assignment,
            sure: true,
            state,
            error: None,
            rip: None,
            encode: None,
            filed: None,
            left_out: None,
        }
    }

    #[test]
    fn a_job_is_as_far_as_its_slowest_wanted_title() {
        let mut job = Job {
            id: 1,
            created: 0,
            disc: Disc {
                kind: DiscKind::Dvd,
                label: "X".into(),
                name: String::new(),
                fingerprint: "f".into(),
            },
            media: None,
            notes: vec![],
            candidates: vec![],
            decision: Decision::Review,
            check: Check::NotNeeded,
            keep_original: false,
            replace: false,
            titles: vec![
                title(TitleState::Pending, Assignment::Skip),
                title(TitleState::Filed, Assignment::Movie),
                title(TitleState::Ripped, Assignment::Extra { name: "a".into() }),
            ],
        };
        assert_eq!(job.stage(), Stage::Review);
        job.decision = Decision::Approved;
        assert_eq!(job.stage(), Stage::Encode);
        job.check = Check::Confirm;
        assert_eq!(job.stage(), Stage::Confirm);
        job.check = Check::Waiting;
        job.titles[2].state = TitleState::Encoded;
        assert_eq!(job.stage(), Stage::Match);
        job.titles[2].state = TitleState::Filed;
        assert_eq!(job.stage(), Stage::Done);
    }

    #[test]
    fn requests_survive_the_wire() {
        let request = Request::Assign {
            job: 3,
            title: 1,
            assignment: Assignment::Episode {
                season: 1,
                number: 2,
                last: Some(3),
            },
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
    }

    #[test]
    fn times_read_like_a_clock() {
        assert_eq!(clock(6127), "1:42:07");
        assert_eq!(clock(65), "1:05");
    }
}
