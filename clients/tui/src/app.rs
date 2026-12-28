// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! What's on screen and what keys do. Keys return the requests to send;
//! nothing here waits for the daemon.

use std::collections::VecDeque;

use linedrive_api::{
    Assignment, Candidate, Job, MediaKind, Request, Response, Snapshot, Stage, Title,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// What a line of input is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// A search; Tab switches between movies and shows.
    Search(MediaKind),
    /// `Title (Year)`, without looking it up.
    Name(MediaKind),
    /// `3`, or `3 5` for season 3 starting at episode 5.
    Season,
    Extra,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Popup {
    Input {
        ask: Ask,
        text: String,
    },
    Results {
        found: Vec<Candidate>,
        selected: usize,
    },
    Approve {
        replace: bool,
    },
    Cancel,
    Log {
        text: String,
        up: u16,
    },
    Help,
}

#[derive(Default)]
pub struct App {
    pub snapshot: Option<Snapshot>,
    /// Why there's no news from the daemon.
    pub offline: Option<String>,
    /// The last error, until the next key.
    pub error: Option<String>,
    pub selected_job: usize,
    /// The job being looked at, if not the list.
    pub open: Option<u32>,
    pub selected_title: usize,
    pub popup: Option<Popup>,
    /// Requests sent and not yet answered, oldest first.
    pub waiting: VecDeque<Request>,
    pub quit: bool,
}

/// Reads `Heat (1995)`.
pub fn name_and_year(text: &str) -> (String, Option<u16>) {
    let text = text.trim();
    if let Some((name, year)) = text.strip_suffix(')').and_then(|t| t.rsplit_once('('))
        && year.len() == 4
        && let Ok(year) = year.parse()
    {
        return (name.trim().to_owned(), Some(year));
    }
    (text.to_owned(), None)
}

impl App {
    pub fn job(&self) -> Option<&Job> {
        let id = self.open?;
        self.snapshot.as_ref()?.jobs.iter().find(|j| j.id == id)
    }

    fn listed(&self) -> Option<&Job> {
        self.snapshot.as_ref()?.jobs.get(self.selected_job)
    }

    pub fn title(&self) -> Option<&Title> {
        self.job()?.titles.get(self.selected_title)
    }

    pub fn update(&mut self, news: Result<Snapshot, String>) {
        match news {
            Ok(snapshot) => {
                let last = snapshot.jobs.len().saturating_sub(1);
                self.selected_job = self.selected_job.min(last);
                self.snapshot = Some(snapshot);
                self.offline = None;
                if self.open.is_some() && self.job().is_none() {
                    self.open = None;
                    self.popup = None;
                }
            }
            Err(e) => self.offline = Some(e),
        }
    }

    /// Takes the answer to the oldest waiting request.
    pub fn answer(&mut self, answer: Result<Response, String>) {
        self.waiting.pop_front();
        match answer {
            Ok(Response::Candidates(found)) if found.is_empty() => {
                self.error = Some("Nothing found. Press n to type the name instead.".into());
            }
            Ok(Response::Candidates(found)) => {
                self.popup = Some(Popup::Results { found, selected: 0 });
            }
            Ok(Response::Log(text)) => self.popup = Some(Popup::Log { text, up: 0 }),
            Ok(_) => {}
            Err(e) => self.error = Some(e),
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Vec<Request> {
        self.error = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = key.code == KeyCode::Char('c');
            return vec![];
        }
        let requests = if let Some(popup) = self.popup.take() {
            self.popup_key(popup, key.code)
        } else if self.open.is_some() {
            self.job_key(key.code)
        } else {
            self.list_key(key.code)
        };
        self.waiting.extend(requests.iter().cloned());
        requests
    }

    fn list_key(&mut self, key: KeyCode) -> Vec<Request> {
        let jobs = self.snapshot.as_ref().map_or(0, |s| s.jobs.len());
        match key {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Down | KeyCode::Char('j') if self.selected_job + 1 < jobs => {
                self.selected_job += 1;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected_job = self.selected_job.saturating_sub(1);
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                self.open = self.listed().map(|j| j.id);
                self.selected_title = self
                    .job()
                    .and_then(|j| j.titles.iter().position(Title::wanted))
                    .unwrap_or(0);
            }
            KeyCode::Char('o') => return vec![Request::Eject { drive: None }],
            KeyCode::Char('R') => return vec![Request::Rescan { drive: None }],
            KeyCode::Char('D') => {
                if let Some(job) = self.listed() {
                    return vec![Request::Remove { job: job.id }];
                }
            }
            KeyCode::Char('?') => self.popup = Some(Popup::Help),
            _ => {}
        }
        vec![]
    }

    fn job_key(&mut self, key: KeyCode) -> Vec<Request> {
        let Some(job) = self.job().cloned() else {
            self.open = None;
            return vec![];
        };
        let id = job.id;
        match key {
            KeyCode::Char('q') | KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => {
                self.open = None;
            }
            KeyCode::Down | KeyCode::Char('j') if self.selected_title + 1 < job.titles.len() => {
                self.selected_title += 1;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected_title = self.selected_title.saturating_sub(1);
            }
            KeyCode::Char('L') => {
                return vec![Request::Log {
                    job: id,
                    lines: 500,
                }];
            }
            KeyCode::Char('?') => self.popup = Some(Popup::Help),
            KeyCode::Char('r') => {
                return vec![Request::Retry {
                    job: id,
                    rip: false,
                }];
            }
            KeyCode::Char('R') if job.failure().is_some() => {
                return vec![Request::Retry { job: id, rip: true }];
            }
            // What failed can be left out of what's under way.
            KeyCode::Char(' ') if job.stage() != Stage::Review && job.failure().is_some() => {
                match job.titles.get(self.selected_title) {
                    Some(t) if t.wanted() && t.error.is_some() => {
                        return vec![Request::Skip {
                            job: id,
                            title: Some(t.index),
                        }];
                    }
                    _ if job.stage() == Stage::Confirm => {
                        return self.assign_key(&job, MediaKind::Show, key);
                    }
                    _ => self.error = Some("Move to the title that failed first".into()),
                }
            }
            KeyCode::Char('c') if !matches!(job.stage(), Stage::Done | Stage::Cancelled) => {
                self.popup = Some(Popup::Cancel);
            }
            key if job.stage() == Stage::Review => return self.review_key(&job, key),
            // Which episode each file is can still change; what's ripped can't.
            KeyCode::Char('a') | KeyCode::Enter
                if matches!(job.stage(), Stage::Confirm | Stage::Match) =>
            {
                self.popup = Some(Popup::Approve { replace: false });
            }
            KeyCode::Char('t') if job.stage() == Stage::Confirm => {
                return vec![Request::Listen { job: id }];
            }
            KeyCode::Char('S') if job.stage() == Stage::Confirm => {
                self.popup = Some(Popup::Input {
                    ask: Ask::Season,
                    text: String::new(),
                });
            }
            key if job.stage() == Stage::Confirm => {
                return self.assign_key(&job, MediaKind::Show, key);
            }
            _ => {}
        }
        vec![]
    }

    fn review_key(&mut self, job: &Job, key: KeyCode) -> Vec<Request> {
        let kind = job.media.as_ref().map_or(MediaKind::Movie, |m| m.kind);
        let name = || {
            job.media
                .as_ref()
                .map_or_else(|| job.disc.name.clone(), |m| m.title.clone())
        };
        let input = |ask, text| Some(Popup::Input { ask, text });
        match key {
            KeyCode::Char('a') | KeyCode::Enter => {
                self.popup = Some(Popup::Approve { replace: false });
            }
            KeyCode::Char('s' | '/') => self.popup = input(Ask::Search(kind), name()),
            KeyCode::Char('n') => {
                let name = job.media.as_ref().map_or_else(name, |m| m.full_name());
                self.popup = input(Ask::Name(kind), name);
            }
            KeyCode::Char('S') if kind == MediaKind::Show => {
                self.popup = input(Ask::Season, String::new());
            }
            KeyCode::Char('e') => {
                return vec![Request::KeepOriginal {
                    job: job.id,
                    keep: !job.keep_original,
                }];
            }
            key => return self.assign_key(job, kind, key),
        }
        vec![]
    }

    /// Keys that change what the selected title is.
    fn assign_key(&mut self, job: &Job, kind: MediaKind, key: KeyCode) -> Vec<Request> {
        let at = self.selected_title;
        let Some(title) = job.titles.get(at) else {
            return vec![];
        };
        let assign = |title: &Title, assignment| Request::Assign {
            job: job.id,
            title: title.index,
            assignment,
        };
        let season = job.media.as_ref().and_then(|m| m.season).unwrap_or(1);
        match key {
            KeyCode::Char(' ') => {
                let to = match (&title.assignment, kind) {
                    (Assignment::Skip, MediaKind::Movie) => Assignment::Movie,
                    (Assignment::Skip, MediaKind::Show) => Assignment::Episode {
                        season,
                        number: free_episode(job, season),
                        last: None,
                    },
                    _ => Assignment::Skip,
                };
                let mut out = vec![];
                // There's one movie on a disc; choosing it unchooses the other.
                if to == Assignment::Movie {
                    out.extend(
                        job.titles
                            .iter()
                            .filter(|t| t.assignment == Assignment::Movie)
                            .map(|t| assign(t, Assignment::Skip)),
                    );
                }
                out.push(assign(title, to));
                out
            }
            KeyCode::Char('x') => {
                let text = match &title.assignment {
                    Assignment::Extra { name } => name.clone(),
                    _ => title.known_as.clone().unwrap_or_default(),
                };
                self.popup = Some(Popup::Input {
                    ask: Ask::Extra,
                    text,
                });
                vec![]
            }
            KeyCode::Char('+' | '=' | '-') => {
                let up = key != KeyCode::Char('-');
                let Assignment::Episode {
                    season,
                    number,
                    last,
                } = title.assignment
                else {
                    return vec![];
                };
                let step = |n: u16| {
                    if up {
                        n.saturating_add(1)
                    } else {
                        n.saturating_sub(1)
                    }
                };
                vec![assign(
                    title,
                    Assignment::Episode {
                        season,
                        number: step(number),
                        last: last.map(step),
                    },
                )]
            }
            KeyCode::Char('2') => {
                let Assignment::Episode {
                    season,
                    number,
                    last,
                } = title.assignment
                else {
                    return vec![];
                };
                let last = last.is_none().then_some(number + 1);
                vec![assign(
                    title,
                    Assignment::Episode {
                        season,
                        number,
                        last,
                    },
                )]
            }
            // Swap with the title above or below that's also wanted.
            KeyCode::Char('[' | ']') if title.wanted() => {
                let other = if key == KeyCode::Char('[') {
                    job.titles[..at].iter().rposition(Title::wanted)
                } else {
                    job.titles[at + 1..]
                        .iter()
                        .position(Title::wanted)
                        .map(|p| p + at + 1)
                };
                let Some(other) = other else {
                    return vec![];
                };
                self.selected_title = other;
                let other = &job.titles[other];
                vec![
                    assign(title, other.assignment.clone()),
                    assign(other, title.assignment.clone()),
                ]
            }
            _ => vec![],
        }
    }

    fn popup_key(&mut self, popup: Popup, key: KeyCode) -> Vec<Request> {
        if key == KeyCode::Esc {
            return vec![];
        }
        match popup {
            Popup::Help => vec![],
            Popup::Log { text, up } => {
                let up = match key {
                    KeyCode::Up | KeyCode::Char('k') => up.saturating_add(1),
                    KeyCode::Down | KeyCode::Char('j') => up.saturating_sub(1),
                    KeyCode::PageUp => up.saturating_add(20),
                    KeyCode::PageDown => up.saturating_sub(20),
                    _ => return vec![],
                };
                self.popup = Some(Popup::Log { text, up });
                vec![]
            }
            Popup::Cancel => match (key, self.open) {
                (KeyCode::Enter | KeyCode::Char('y'), Some(job)) => vec![Request::Cancel { job }],
                _ => vec![],
            },
            Popup::Approve { replace } => match (key, self.open) {
                (KeyCode::Enter | KeyCode::Char('y'), Some(job)) => {
                    vec![Request::Approve { job, replace }]
                }
                (KeyCode::Char('r'), _) => {
                    self.popup = Some(Popup::Approve { replace: !replace });
                    vec![]
                }
                _ => vec![],
            },
            Popup::Results { found, selected } => {
                let selected = match key {
                    KeyCode::Down | KeyCode::Char('j') => (selected + 1).min(found.len() - 1),
                    KeyCode::Up | KeyCode::Char('k') => selected.saturating_sub(1),
                    KeyCode::Enter => return self.choose(&found[selected]),
                    _ => selected,
                };
                self.popup = Some(Popup::Results { found, selected });
                vec![]
            }
            Popup::Input { mut ask, mut text } => {
                match key {
                    KeyCode::Enter => return self.entered(ask, &text),
                    KeyCode::Backspace => _ = text.pop(),
                    KeyCode::Char(c) => text.push(c),
                    KeyCode::Tab => {
                        let other = |kind| match kind {
                            MediaKind::Movie => MediaKind::Show,
                            MediaKind::Show => MediaKind::Movie,
                        };
                        ask = match ask {
                            Ask::Search(kind) => Ask::Search(other(kind)),
                            Ask::Name(kind) => Ask::Name(other(kind)),
                            ask => ask,
                        };
                    }
                    _ => {}
                }
                self.popup = Some(Popup::Input { ask, text });
                vec![]
            }
        }
    }

    fn choose(&self, candidate: &Candidate) -> Vec<Request> {
        let Some(job) = self.job() else {
            return vec![];
        };
        vec![Request::Identify {
            job: job.id,
            kind: candidate.kind,
            tmdb: candidate.tmdb,
            imdb: candidate.imdb.clone(),
            title: None,
            year: None,
            season: job.media.as_ref().and_then(|m| m.season),
            first_episode: None,
        }]
    }

    fn entered(&mut self, ask: Ask, text: &str) -> Vec<Request> {
        let Some(job) = self.job() else {
            return vec![];
        };
        let id = job.id;
        let season = job.media.as_ref().and_then(|m| m.season);
        match ask {
            Ask::Search(kind) => {
                let (query, year) = name_and_year(text);
                if query.is_empty() {
                    return vec![];
                }
                vec![Request::Search { kind, query, year }]
            }
            Ask::Name(kind) => {
                let (title, year) = name_and_year(text);
                vec![Request::Identify {
                    job: id,
                    kind,
                    tmdb: None,
                    imdb: None,
                    title: Some(title),
                    year,
                    season,
                    first_episode: None,
                }]
            }
            Ask::Season => {
                let numbers: Option<Vec<u16>> = text
                    .split(|c: char| !c.is_ascii_digit())
                    .filter(|p| !p.is_empty())
                    .map(|p| p.parse().ok())
                    .collect();
                let numbers = numbers.unwrap_or_default();
                let (Some(&season), Some(media)) = (numbers.first(), job.media.as_ref()) else {
                    self.error = Some("Type a season, or a season and first episode: 3 5".into());
                    return vec![];
                };
                if job.stage() == Stage::Confirm {
                    let Some(&first) = numbers.get(1) else {
                        self.error = Some("Type the first episode as well: 8 16".into());
                        return vec![];
                    };
                    return number_from(job, season, first);
                }
                vec![Request::Identify {
                    job: id,
                    kind: MediaKind::Show,
                    tmdb: media.tmdb,
                    imdb: media.imdb.clone(),
                    title: Some(media.title.clone()),
                    year: media.year,
                    season: Some(season),
                    first_episode: numbers.get(1).copied(),
                }]
            }
            Ask::Extra => {
                let Some(title) = self.title() else {
                    return vec![];
                };
                vec![Request::Assign {
                    job: id,
                    title: title.index,
                    assignment: Assignment::Extra {
                        name: text.trim().to_owned(),
                    },
                }]
            }
        }
    }
}

/// Numbers a disc's episodes in order from `first`.
fn number_from(job: &Job, season: u16, first: u16) -> Vec<Request> {
    let mut next = first;
    let mut out = Vec::new();
    for title in &job.titles {
        // One that failed and was left out keeps its place.
        let becomes = title.left_out.as_ref().unwrap_or(&title.assignment);
        let &Assignment::Episode { number, last, .. } = becomes else {
            continue;
        };
        let more = last.map_or(0, |last| last.saturating_sub(number));
        if title.left_out.is_some() {
            next = next.saturating_add(more).saturating_add(1);
            continue;
        }
        out.push(Request::Assign {
            job: job.id,
            title: title.index,
            assignment: Assignment::Episode {
                season,
                number: next,
                last: last.map(|_| next.saturating_add(more)),
            },
        });
        next = next.saturating_add(more).saturating_add(1);
    }
    out
}

/// One past the last episode on the disc.
fn free_episode(job: &Job, season: u16) -> u16 {
    job.titles
        .iter()
        .filter_map(|t| match t.assignment {
            Assignment::Episode {
                season: s,
                number,
                last,
            } if s == season => Some(last.unwrap_or(number)),
            _ => None,
        })
        .max()
        .map_or(1, |n| n.saturating_add(1))
}

#[cfg(test)]
pub mod tests {
    use linedrive_api::{
        Activity, Check, Decision, Disc, DiscKind, Drive, DriveState, Episode, Failure, Media,
        TitleState,
    };

    use super::*;

    fn title(index: u32, minutes: u32, assignment: Assignment) -> Title {
        Title {
            index,
            source: format!("{:05}.mpls", 800 + index),
            seconds: minutes * 60 + 7,
            bytes: u64::from(minutes) * 210_000_000,
            chapters: 6,
            resolution: "1920x1080".into(),
            audio: vec!["English DTS-HD MA 6".into()],
            subtitles: 2,
            segments: String::new(),
            known_as: None,
            assignment,
            sure: index != 2,
            state: TitleState::Pending,
            error: None,
            rip: None,
            encode: None,
            filed: None,
            left_out: None,
        }
    }

    pub fn episode(number: u16) -> Assignment {
        Assignment::Episode {
            season: 2,
            number,
            last: None,
        }
    }

    pub fn app() -> App {
        let mut extra = title(4, 12, Assignment::Skip);
        extra.known_as = Some("Gag Reel".into());
        let show = Job {
            id: 7,
            created: 0,
            disc: Disc {
                kind: DiscKind::Bluray,
                label: "NIGHT_TRAIN_S2_D1".into(),
                name: "Night Train: Season 2 Disc 1".into(),
                fingerprint: "x".into(),
            },
            media: Some(Media {
                kind: MediaKind::Show,
                title: "Night Train".into(),
                year: Some(2011),
                tmdb: Some(1),
                imdb: None,
                season: Some(2),
                episodes: [
                    "Departures",
                    "The Switchyard",
                    "Dead Freight Lane",
                    "Cold Iron",
                ]
                .iter()
                .zip(1..)
                .map(|(name, number)| Episode {
                    number,
                    name: (*name).into(),
                    minutes: Some(44),
                })
                .collect(),
            }),
            notes: vec!["Some episode numbers are guesses (marked ?). Check them.".into()],
            candidates: vec![],
            decision: Decision::Review,
            check: Check::NotNeeded,
            keep_original: false,
            replace: false,
            titles: vec![
                title(0, 132, Assignment::Skip),
                title(1, 44, episode(1)),
                title(2, 43, episode(2)),
                title(3, 47, episode(3)),
                extra,
            ],
        };
        let mut movie = show.clone();
        movie.id = 6;
        movie.media = Some(Media {
            kind: MediaKind::Movie,
            title: "The Long Haul".into(),
            year: Some(1987),
            tmdb: None,
            imdb: None,
            season: None,
            episodes: vec![],
        });
        movie.decision = Decision::Approved;
        movie.titles = vec![title(0, 118, Assignment::Movie)];
        movie.titles[0].state = TitleState::Ripped;
        App {
            snapshot: Some(Snapshot {
                version: "26.0.0".into(),
                drives: vec![Drive {
                    path: "/dev/sr0".into(),
                    state: DriveState::Job { id: 7 },
                }],
                jobs: vec![show, movie],
                activity: vec![Activity {
                    job: 6,
                    title: 0,
                    stage: Stage::Encode,
                    percent: 42.0,
                    eta_seconds: Some(754),
                }],
            }),
            ..App::default()
        }
    }

    pub fn press(app: &mut App, keys: &str) -> Vec<Request> {
        keys.chars()
            .flat_map(|c| {
                let code = match c {
                    '\n' => KeyCode::Enter,
                    '\t' => KeyCode::Tab,
                    '\x08' => KeyCode::Backspace,
                    '\x1b' => KeyCode::Esc,
                    c => KeyCode::Char(c),
                };
                app.key(code.into())
            })
            .collect()
    }

    fn assign(title: u32, assignment: Assignment) -> Request {
        Request::Assign {
            job: 7,
            title,
            assignment,
        }
    }

    #[test]
    fn approving_takes_two_keys() {
        let mut app = app();
        assert_eq!(press(&mut app, "\na"), []);
        assert_eq!(
            press(&mut app, "\n"),
            [Request::Approve {
                job: 7,
                replace: false
            }]
        );
        assert_eq!(press(&mut app, "a\x1b"), []);
        assert_eq!(press(&mut app, "q"), []);
        assert!(app.open.is_none() && !app.quit);
    }

    #[test]
    fn episodes_can_be_moved_swapped_and_skipped() {
        let mut app = app();
        // Opens on the first title that's wanted.
        assert_eq!(press(&mut app, "\n+"), [assign(1, episode(2))]);
        assert_eq!(
            press(&mut app, "]"),
            [assign(1, episode(2)), assign(2, episode(1))]
        );
        assert_eq!(app.selected_title, 2);
        assert_eq!(press(&mut app, " "), [assign(2, Assignment::Skip)]);
        assert_eq!(press(&mut app, "jj "), [assign(4, episode(4))]);
    }

    #[test]
    fn what_failed_can_be_left_out() {
        let mut app = app();
        let job = &mut app.snapshot.as_mut().unwrap().jobs[0];
        job.decision = Decision::Approved;
        job.titles[2].error = Some(Failure {
            stage: Stage::Rip,
            message: "scratched".into(),
            retry_at: None,
        });
        assert_eq!(press(&mut app, "\n "), []);
        assert!(app.error.is_some());
        let skip = Request::Skip {
            job: 7,
            title: Some(2),
        };
        assert_eq!(press(&mut app, "j "), [skip]);

        // Numbering the rest leaves room for it.
        let job = &mut app.snapshot.as_mut().unwrap().jobs[0];
        let title = &mut job.titles[2];
        title.error = None;
        title.left_out = Some(std::mem::take(&mut title.assignment));
        let sent = number_from(job, 2, 5);
        assert_eq!(sent, [assign(1, episode(5)), assign(3, episode(7))]);
    }

    #[test]
    fn extras_offer_their_known_name() {
        let mut app = app();
        let extra = |name: &str| assign(4, Assignment::Extra { name: name.into() });
        assert_eq!(press(&mut app, "\njjjx\n"), [extra("Gag Reel")]);
        assert_eq!(press(&mut app, "x\x08\x08\x08\x08\x08\n"), [extra("Gag")]);
    }

    #[test]
    fn searching_and_choosing() {
        let mut app = app();
        let sent = press(&mut app, "\ns (1995)\t\n");
        assert_eq!(
            sent,
            [Request::Search {
                kind: MediaKind::Movie,
                query: "Night Train".into(),
                year: Some(1995)
            }]
        );
        assert_eq!(app.waiting.len(), 1);
        app.answer(Ok(Response::Candidates(vec![Candidate {
            kind: MediaKind::Movie,
            tmdb: Some(9),
            imdb: None,
            title: "Night Train".into(),
            year: Some(1995),
            overview: String::new(),
        }])));
        assert!(app.waiting.is_empty());
        assert!(matches!(
            press(&mut app, "j\n")[..],
            [Request::Identify { tmdb: Some(9), .. }]
        ));
    }

    #[test]
    fn a_season_and_first_episode() {
        let mut app = app();
        assert!(matches!(
            press(&mut app, "\nS3 5\n")[..],
            [Request::Identify {
                season: Some(3),
                first_episode: Some(5),
                ..
            }]
        ));
        assert_eq!(press(&mut app, "Sx\n"), []);
        assert!(app.error.is_some());
    }

    #[test]
    fn a_job_under_way_cannot_be_edited() {
        let mut app = app();
        assert_eq!(press(&mut app, "j\n x+a\n"), []);
        assert_eq!(press(&mut app, "cy"), [Request::Cancel { job: 6 }]);
    }

    #[test]
    fn episodes_can_be_put_right_before_filing() {
        let mut app = app();
        let job = &mut app.snapshot.as_mut().unwrap().jobs[0];
        job.decision = Decision::Approved;
        job.check = Check::Confirm;
        for t in &mut job.titles {
            t.state = TitleState::Encoded;
        }
        assert_eq!(press(&mut app, "\n+"), [assign(1, episode(2))]);
        // The disc is done with, so what it is can't change.
        assert_eq!(press(&mut app, "sne"), []);
        assert!(app.popup.is_none());
        let from = |title, number| {
            assign(
                title,
                Assignment::Episode {
                    season: 8,
                    number,
                    last: None,
                },
            )
        };
        assert_eq!(
            press(&mut app, "S8 16\n"),
            [from(1, 16), from(2, 17), from(3, 18)]
        );
        assert_eq!(press(&mut app, "S8\n"), []);
        assert!(app.error.is_some());
        assert_eq!(press(&mut app, "t"), [Request::Listen { job: 7 }]);
        assert_eq!(
            press(&mut app, "ay"),
            [Request::Approve {
                job: 7,
                replace: false
            }]
        );
    }

    #[test]
    fn names_with_years() {
        assert_eq!(name_and_year("Heat (1995)"), ("Heat".into(), Some(1995)));
        assert_eq!(name_and_year("M (x)"), ("M (x)".into(), None));
        assert_eq!(name_and_year(" "), (String::new(), None));
    }

    #[test]
    fn a_job_that_goes_away_closes() {
        let mut app = app();
        press(&mut app, "\n");
        let mut snapshot = app.snapshot.clone().unwrap();
        snapshot.jobs.clear();
        app.update(Ok(snapshot));
        assert!(app.open.is_none());
        assert_eq!(press(&mut app, "\njD"), []);
    }
}
