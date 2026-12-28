// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! The jobs, and the threads that move them along.
//!
//! Each drive has a thread that scans, waits for approval, then rips. One
//! thread encodes and one files, so the next disc can rip meanwhile. They
//! share nothing but [`State`]; every step a title finishes is saved before
//! the next starts.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use linedrive_api::{
    Activity, Assignment, Candidate, Check, Decision, Disc, Drive as DriveInfo, DriveState,
    Failure, Job, Media, MediaKind, Request, Response, Snapshot, Stage, Staged, Title, TitleState,
};
use tracing::{error, info, warn};

use crate::{
    config::Config,
    dialogue::{self, Matcher},
    discdb::Index,
    drive::{Drive, Tray},
    guess, library,
    lookup::Lookup,
    makemkv,
    notify::Notifier,
    process::{self, Cancelled},
    store::Store,
    subtitles::{OutOfDownloads, Session, Subtitles},
};

/// How long to wait before trying to file something again.
const FILE_RETRY: u64 = 10 * 60;

struct Slot {
    path: PathBuf,
    state: DriveState,
    eject: bool,
    rescan: bool,
}

struct State {
    jobs: BTreeMap<u32, Job>,
    drives: Vec<Slot>,
    activity: Vec<Activity>,
}

pub struct Daemon {
    config: Config,
    index: Index,
    lookup: Option<Lookup>,
    subtitles: Option<Subtitles>,
    notifier: Notifier,
    store: Store,
    state: Mutex<State>,
    changed: Condvar,
    /// How often a drive is checked.
    poll: Duration,
}

/// What a disc was made out to be.
#[derive(Default)]
struct Identity {
    media: Option<Media>,
    candidates: Vec<Candidate>,
    notes: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Free bytes on the filesystem holding `path`.
fn free_space(path: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `name` is a C string and `stats` has room for the result.
    if unsafe { libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("checking space in {}", path.display()));
    }
    // SAFETY: statvfs succeeded, so it filled `stats` in.
    let stats = unsafe { stats.assume_init() };
    Ok(stats.f_bavail * stats.f_frsize)
}

impl Daemon {
    pub fn new(config: Config, poll: Duration) -> Result<Arc<Self>> {
        let store = Store::open(&config.state_dir)?;
        fs::create_dir_all(&config.staging_dir)
            .with_context(|| format!("making {}", config.staging_dir.display()))?;
        let index = match &config.disc_index {
            Some(path) => Index::load(path)?,
            None => Index::default(),
        };
        info!("{} known discs", index.len());
        let jobs = store.load()?.into_iter().map(|j| (j.id, j)).collect();
        let drives = config
            .drives
            .iter()
            .map(|path| Slot {
                path: path.clone(),
                state: DriveState::Empty,
                eject: false,
                rescan: false,
            })
            .collect();
        Ok(Arc::new(Self {
            lookup: Lookup::new(&config)?,
            subtitles: config
                .listen
                .as_ref()
                .map(|listen| {
                    Subtitles::new(
                        config.state_dir.join("subtitles"),
                        &listen.language,
                        listen.opensubtitles.as_ref(),
                    )
                })
                .transpose()?,
            notifier: Notifier::new(config.ntfy.as_ref())?,
            index,
            store,
            state: Mutex::new(State {
                jobs,
                drives,
                activity: vec![],
            }),
            changed: Condvar::new(),
            poll,
            config,
        }))
    }

    /// Starts the threads. `drives` are the configured ones, in order.
    pub fn start(self: &Arc<Self>, drives: Vec<Box<dyn Drive>>) {
        for (slot, drive) in drives.into_iter().enumerate() {
            let daemon = Arc::clone(self);
            thread::spawn(move || daemon.drive_loop(slot, &*drive));
        }
        for stage in [Stage::Encode, Stage::File] {
            let daemon = Arc::clone(self);
            thread::spawn(move || daemon.work_loop(stage));
        }
        if self.subtitles.is_some() {
            let daemon = Arc::clone(self);
            thread::spawn(move || daemon.match_loop());
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, job: &Job) {
        if let Err(e) = self.store.save(job) {
            error!("{e:#}");
        }
        self.changed.notify_all();
    }

    /// Changes a job and saves it.
    fn update<T>(&self, id: u32, change: impl FnOnce(&mut Job) -> Result<T>) -> Result<T> {
        let mut state = self.lock();
        let job = state
            .jobs
            .get_mut(&id)
            .with_context(|| format!("there's no job {id}"))?;
        let result = change(job)?;
        self.save(job);
        Ok(result)
    }

    fn update_title(&self, id: u32, index: u32, change: impl FnOnce(&mut Title)) {
        let result = self.update(id, |job| {
            if let Some(title) = job.titles.iter_mut().find(|t| t.index == index) {
                change(title);
            }
            Ok(())
        });
        if let Err(e) = result {
            warn!("{e:#}");
        }
    }

    fn job(&self, id: u32) -> Result<Job> {
        self.lock()
            .jobs
            .get(&id)
            .cloned()
            .with_context(|| format!("there's no job {id}"))
    }

    fn approved(&self, id: u32) -> bool {
        self.lock()
            .jobs
            .get(&id)
            .is_some_and(|j| j.decision == Decision::Approved)
    }

    fn staging(&self, id: u32) -> PathBuf {
        self.config.staging_dir.join(format!("job-{id}"))
    }

    fn stall(&self) -> Duration {
        Duration::from_secs(self.config.stall_minutes * 60)
    }

    // ---- Drives -----------------------------------------------------------

    fn set_drive(&self, slot: usize, state: DriveState) {
        self.lock().drives[slot].state = state;
        self.changed.notify_all();
    }

    fn drive_loop(&self, slot: usize, drive: &dyn Drive) {
        // The job for the disc that's in, once scanned.
        let mut current: Option<u32> = None;
        // Whether this disc has been seen to, so it isn't scanned again.
        let mut scanned = false;
        let mut starting = true;
        loop {
            let (eject, rescan) = {
                let mut state = self.lock();
                let slot = &mut state.drives[slot];
                (
                    std::mem::take(&mut slot.eject),
                    std::mem::take(&mut slot.rescan),
                )
            };
            if eject && let Err(e) = drive.eject() {
                warn!("{e:#}");
            }
            if rescan {
                (current, scanned) = (None, false);
            }
            match drive.tray() {
                Err(e) => {
                    (current, scanned) = (None, false);
                    self.set_drive(
                        slot,
                        DriveState::Failed {
                            message: format!("{e:#}"),
                        },
                    );
                }
                Ok(tray @ (Tray::Empty | Tray::Loading)) => {
                    (current, scanned) = (None, false);
                    let state = if tray == Tray::Empty {
                        DriveState::Empty
                    } else {
                        DriveState::Loading
                    };
                    self.set_drive(slot, state);
                }
                Ok(Tray::Disc) if !scanned => {
                    scanned = true;
                    self.set_drive(slot, DriveState::Scanning);
                    match self.scan(slot, drive.path(), starting) {
                        Ok(id) => {
                            current = Some(id);
                            self.set_drive(slot, DriveState::Job { id });
                        }
                        Err(e) => {
                            let message = format!("{e:#}");
                            if !e.is::<Cancelled>() {
                                self.notifier.send("Can't read the disc", &message);
                            }
                            self.set_drive(slot, DriveState::Failed { message });
                        }
                    }
                }
                Ok(Tray::Disc) => {}
            }
            starting = false;
            if let Some(id) = current
                && self.rip_pending(id, drive.path())
                && self.config.eject
            {
                if let Err(e) = drive.eject() {
                    warn!("{e:#}");
                }
                // If it didn't open, don't keep trying.
                current = None;
            }
            let state = self.lock();
            let slot = &state.drives[slot];
            if !slot.eject && !slot.rescan {
                drop(self.changed.wait_timeout(state, self.poll));
            }
        }
    }

    /// Reads what's on the disc and finds or makes its job. `starting`: the
    /// disc was in before the daemon started, so a finished job for it isn't
    /// a wish to rip it again.
    fn scan(&self, slot: usize, drive: &Path, starting: bool) -> Result<u32> {
        let mut report = makemkv::Report::default();
        let log_path = self.config.state_dir.join(format!("logs/scan-{slot}.log"));
        let mut log = fs::File::create(&log_path)?;
        let mut command = Command::new(&self.config.tools.makemkvcon);
        command
            .args(["-r", "--cache=1", "--progress=-same"])
            .arg(format!("--minlength={}", self.config.min_title_seconds))
            .arg("info")
            .arg(format!("dev:{}", drive.display()));
        process::run(
            &mut command,
            &mut log,
            self.stall(),
            &|| self.lock().drives[slot].eject,
            |line| {
                if let Some(line) = makemkv::parse(line) {
                    report.add(line);
                }
                makemkv::worth_logging(line)
            },
        )?;
        let mut titles = report.titles();
        if titles.is_empty() {
            bail!(report.problem().unwrap_or_else(|| format!(
                "MakeMKV found no titles over {} minutes. The last it said: {}",
                self.config.min_title_seconds / 60,
                report.last_words()
            )));
        }
        let disc = report.disc();

        let (open, finished) = {
            let state = self.lock();
            let mut same = state
                .jobs
                .values()
                .rev()
                .filter(|j| j.disc.fingerprint == disc.fingerprint);
            let latest = same.next().map(|j| (j.id, j.stage(), j.name()));
            match latest {
                Some((id, Stage::Done | Stage::Cancelled, name)) => (None, Some((id, name))),
                Some((id, ..)) => (Some(id), None),
                None => (None, None),
            }
        };
        if let Some(id) = open {
            info!("disc for job {id} is in");
            return Ok(id);
        }
        if starting && let Some((id, _)) = finished {
            return Ok(id);
        }

        let mut identity = self.identify_disc(&disc, &mut titles);
        if let Some((id, name)) = finished {
            identity
                .notes
                .insert(0, format!("Seen before, as job {id} ({name})."));
        }
        let job = {
            let mut state = self.lock();
            let id = state.jobs.keys().next_back().map_or(1, |id| id + 1);
            let job = Job {
                id,
                created: now(),
                keep_original: self.config.encode.args(disc.kind).is_empty(),
                disc,
                media: identity.media,
                notes: identity.notes,
                candidates: identity.candidates,
                decision: Decision::Review,
                check: Check::NotNeeded,
                replace: false,
                titles,
            };
            self.save(&job);
            state.jobs.insert(id, job.clone());
            job
        };
        if let Err(e) = fs::rename(&log_path, self.store.log_path(job.id)) {
            warn!("keeping the scan's log: {e}");
        }
        self.notifier.send(&job.name(), "ready to check");
        Ok(job.id)
    }

    /// Rips a job's waiting titles. Returns whether the disc can come out:
    /// everything wanted is ripped, or the job was cancelled.
    fn rip_pending(&self, id: u32, drive: &Path) -> bool {
        loop {
            let Ok(job) = self.job(id) else {
                return true;
            };
            match job.decision {
                Decision::Review => return false,
                Decision::Cancelled => return true,
                Decision::Approved => {}
            }
            let pending: Vec<_> = job
                .wanted()
                .filter(|t| t.state == TitleState::Pending)
                .collect();
            let Some(&title) = pending.iter().find(|t| t.error.is_none()) else {
                // Titles that failed wait for a retry, with the disc in.
                let ripped = pending.is_empty();
                if ripped && job.stage() != Stage::Done {
                    self.notifier
                        .send(&job.name(), "ripped; the disc can come out");
                }
                return ripped;
            };
            let result = self.step(&job, title, Stage::Rip, |progress| {
                self.rip(&job, title, drive, progress)
            });
            if let Some(file) = result {
                self.update_title(id, title.index, |t| {
                    t.state = if job.keep_original {
                        TitleState::Encoded
                    } else {
                        TitleState::Ripped
                    };
                    t.rip = Some(file);
                    t.encode = None;
                });
            }
        }
    }

    // ---- Stages -----------------------------------------------------------

    /// Runs one stage for one title, with progress, and records how it went.
    fn step<T>(
        &self,
        job: &Job,
        title: &Title,
        stage: Stage,
        work: impl FnOnce(&mut dyn FnMut(f32)) -> Result<T>,
    ) -> Option<T> {
        let start = Instant::now();
        let key = move |a: &Activity| (a.job, a.title, a.stage) == (job.id, title.index, stage);
        self.lock().activity.push(Activity {
            job: job.id,
            title: title.index,
            stage,
            percent: 0.0,
            eta_seconds: None,
        });
        let result = work(&mut |percent| {
            let mut state = self.lock();
            if let Some(a) = state.activity.iter_mut().find(|a| key(a)) {
                a.percent = percent;
                let spent = start.elapsed().as_secs_f32();
                a.eta_seconds = (percent > 1.0 && spent > 5.0)
                    .then_some((spent / percent * (100.0 - percent)) as u64);
            }
        });
        self.lock().activity.retain(|a| !key(a));
        match result {
            Ok(value) => {
                self.update_title(job.id, title.index, |t| t.error = None);
                Some(value)
            }
            Err(_) if !self.approved(job.id) => {
                self.clean_up(job.id);
                None
            }
            Err(e) => {
                let message = format!("{e:#}");
                let again = title.error.as_ref().is_some_and(|f| f.message == message);
                if !again {
                    self.notifier.send(
                        &job.name(),
                        &format!(
                            "title {} failed to {}: {message}",
                            title.index,
                            stage.label()
                        ),
                    );
                }
                // The library may only be away for a while. Everything else
                // would fail the same way again.
                let retry_at = (stage == Stage::File).then(|| now() + FILE_RETRY);
                self.update_title(job.id, title.index, |t| {
                    t.error = Some(Failure {
                        stage,
                        message,
                        retry_at,
                    });
                });
                None
            }
        }
    }

    fn rip(
        &self,
        job: &Job,
        title: &Title,
        drive: &Path,
        progress: &mut dyn FnMut(f32),
    ) -> Result<Staged> {
        let folder = self.staging(job.id).join(format!("title-{}", title.index));
        // Whatever an interrupted rip left.
        if folder.exists() {
            fs::remove_dir_all(&folder)?;
        }
        fs::create_dir_all(&folder)?;
        let free = free_space(&folder)?;
        ensure!(
            free > title.bytes + title.bytes / 20,
            "it needs {} in {}, which has {} free",
            linedrive_api::gigabytes(title.bytes),
            self.config.staging_dir.display(),
            linedrive_api::gigabytes(free)
        );
        let mut report = makemkv::Report::default();
        let mut command = Command::new(&self.config.tools.makemkvcon);
        command
            .args(["-r", "--progress=-same"])
            // Title numbers depend on this, so it has to match the scan's.
            .arg(format!("--minlength={}", self.config.min_title_seconds))
            .arg("mkv")
            .arg(format!("dev:{}", drive.display()))
            .arg(title.index.to_string())
            .arg(&folder);
        let status = process::run(
            &mut command,
            &mut self.store.log(job.id)?,
            self.stall(),
            &|| !self.approved(job.id),
            |line| {
                match makemkv::parse(line) {
                    Some(makemkv::Line::Progress(percent)) => progress(percent),
                    Some(line) => report.add(line),
                    None => {}
                }
                makemkv::worth_logging(line)
            },
        )?;
        if let Some(problem) = report.problem() {
            bail!(problem);
        }
        ensure!(
            status.success(),
            "MakeMKV failed ({status}): {}",
            report.last_words()
        );
        let file = fs::read_dir(&folder)?
            .filter_map(|e| Some(e.ok()?.path()))
            .find(|p| p.extension().is_some_and(|e| e == "mkv"))
            .with_context(|| format!("MakeMKV saved nothing: {}", report.last_words()))?;
        process::check_length(&self.config.tools.ffprobe, &file, title.seconds)
            .context("the rip")?;
        process::settle(&file)
    }

    fn encode(&self, job: &Job, title: &Title, progress: &mut dyn FnMut(f32)) -> Result<Staged> {
        let from = title.rip.as_ref().context("its rip is gone")?;
        let to = self
            .staging(job.id)
            .join(format!("title-{}", title.index))
            .join("encoded.mkv");
        let mut command = Command::new(&self.config.tools.handbrake);
        command
            .arg("--input")
            .arg(&from.path)
            .arg("--output")
            .arg(&to)
            .args(["--format", "av_mkv"])
            .args(self.config.encode.args(job.disc.kind));
        let status = process::run(
            &mut command,
            &mut self.store.log(job.id)?,
            self.stall(),
            &|| !self.approved(job.id),
            |line| match encode_progress(line) {
                Some(percent) => {
                    progress(percent);
                    false
                }
                None => true,
            },
        )?;
        ensure!(status.success(), "HandBrake failed ({status}); see the log");
        process::check_length(&self.config.tools.ffprobe, &to, title.seconds)
            .context("the encode")?;
        process::settle(&to)
    }

    fn file(&self, job: &Job, title: &Title, progress: &mut dyn FnMut(f32)) -> Result<PathBuf> {
        let from = title
            .encode
            .as_ref()
            .or(title.rip.as_ref())
            .context("its file is gone")?;
        let media = job.media.as_ref().context("nobody said what it is")?;
        let to = library::destination(&self.config.library, &self.config.names, media, title)
            .context("that name can't be used")?;
        let root = match media.kind {
            MediaKind::Movie => &self.config.library.movies,
            MediaKind::Show => &self.config.library.shows,
        };
        library::deliver(
            root,
            &from.path,
            &to,
            job.replace,
            &|| !self.approved(job.id),
            progress,
        )?;
        Ok(to)
    }

    /// Encodes or files titles as they become ready, oldest job first.
    fn work_loop(&self, stage: Stage) {
        let ready = if stage == Stage::Encode {
            TitleState::Ripped
        } else {
            TitleState::Encoded
        };
        loop {
            let next = {
                let state = self.lock();
                let time = now();
                state
                    .jobs
                    .values()
                    .filter(|j| j.decision == Decision::Approved)
                    // Files are named once their numbers are settled.
                    .filter(|j| {
                        stage != Stage::File || !matches!(j.check, Check::Waiting | Check::Confirm)
                    })
                    .find_map(|job| {
                        let title = job.wanted().find(|t| {
                            t.state == ready
                                && t.error
                                    .as_ref()
                                    .is_none_or(|e| e.retry_at.is_some_and(|at| at <= time))
                        })?;
                        Some((job.clone(), title.clone()))
                    })
            };
            let Some((job, title)) = next else {
                let state = self.lock();
                drop(self.changed.wait_timeout(state, self.poll));
                continue;
            };
            if self.step_back(&job, &title) {
                continue;
            }
            if stage == Stage::Encode {
                let result = self.step(&job, &title, stage, |p| self.encode(&job, &title, p));
                if let Some(file) = result {
                    self.update_title(job.id, title.index, |t| {
                        t.state = TitleState::Encoded;
                        t.encode = Some(file);
                    });
                }
            } else {
                let result = self.step(&job, &title, stage, |p| self.file(&job, &title, p));
                if let Some(path) = result {
                    self.filed(job.id, title.index, path);
                }
            }
        }
    }

    /// If what a title's next step needs is gone or damaged, puts the title
    /// back to the last step that's still good, and returns true.
    fn step_back(&self, job: &Job, title: &Title) -> bool {
        let whole = |file: &Option<Staged>| file.as_ref().is_some_and(process::is_whole);
        let needed = if title.encode.is_some() {
            &title.encode
        } else {
            &title.rip
        };
        if whole(needed) {
            return false;
        }
        let rip = whole(&title.rip);
        self.update_title(job.id, title.index, |t| {
            t.encode = None;
            t.error = None;
            if rip {
                t.state = TitleState::Ripped;
            } else {
                t.state = TitleState::Pending;
                t.rip = None;
            }
        });
        let message = if rip {
            format!(
                "title {}'s encode was damaged; encoding it again",
                title.index
            )
        } else {
            format!(
                "title {}'s rip was damaged; put the disc in to rip it again",
                title.index
            )
        };
        self.notifier.send(&job.name(), &message);
        true
    }

    // ---- Telling episodes apart ------------------------------------------

    /// Listens to jobs whose episode numbers are guesses, once ripped.
    fn match_loop(&self) {
        loop {
            let next = {
                let state = self.lock();
                state
                    .jobs
                    .values()
                    .find(|j| {
                        j.decision == Decision::Approved
                            && j.check == Check::Waiting
                            && j.stage() != Stage::Rip
                    })
                    .cloned()
            };
            let Some(job) = next else {
                let state = self.lock();
                drop(self.changed.wait_timeout(state, self.poll));
                continue;
            };
            let result = self.match_episodes(&job);
            self.lock()
                .activity
                .retain(|a| (a.job, a.stage) != (job.id, Stage::Match));
            if !self.still_matching(job.id) {
                // Cancelled, or someone took the numbers as they were.
                if !self.approved(job.id) {
                    self.clean_up(job.id);
                }
                continue;
            }
            let (titles, notes) = result.unwrap_or_else(|e| {
                let note = format!("Couldn't check the episodes by listening: {e:#}");
                (job.titles.clone(), vec![note])
            });
            let settled = notes.is_empty();
            let result = self.update(job.id, |job| {
                for t in &mut job.titles {
                    if let Some(found) = titles.iter().find(|f| f.index == t.index) {
                        t.assignment = found.assignment.clone();
                        t.sure = found.sure;
                    }
                }
                job.notes = notes;
                job.check = if settled {
                    Check::Settled
                } else {
                    Check::Confirm
                };
                Ok(())
            });
            match result {
                Ok(()) if settled => {
                    info!("job {}: what's said fits the episode numbers", job.id);
                }
                Ok(()) => self
                    .notifier
                    .send(&job.name(), "check the episode numbers before it's filed"),
                Err(e) => warn!("{e:#}"),
            }
        }
    }

    fn still_matching(&self, id: u32) -> bool {
        self.lock()
            .jobs
            .get(&id)
            .is_some_and(|j| j.decision == Decision::Approved && j.check == Check::Waiting)
    }

    /// Listens to a job's episodes. Returns its titles with their numbers put
    /// right, and what to check; nothing to check if they were right.
    fn match_episodes(&self, job: &Job) -> Result<(Vec<Title>, Vec<String>)> {
        let (Some(listen), Some(subtitles)) = (&self.config.listen, &self.subtitles) else {
            bail!("listening isn't set up");
        };
        let media = job.media.as_ref().context("nobody said what it is")?;
        let cancelled = || !self.still_matching(job.id);
        let mut titles = job.titles.clone();
        // Each episode title, with its season, first number, and how many
        // episodes it holds.
        let mut episodes: Vec<(usize, u16, u16, u16)> = titles
            .iter()
            .enumerate()
            // Those are done with; their files are gone.
            .filter(|(_, t)| t.state != TitleState::Filed)
            .filter_map(|(i, t)| match t.assignment {
                Assignment::Episode {
                    season,
                    number,
                    last,
                } => Some((i, season, number, last.map_or(1, |l| l - number + 1))),
                _ => None,
            })
            .collect();
        episodes.sort_by_key(|e| e.2);
        let &(_, season, lowest, _) = episodes.first().context("it has no episodes")?;
        ensure!(
            episodes.iter().all(|e| e.1 == season),
            "it holds more than one season"
        );
        let highest = episodes
            .iter()
            .map(|e| e.2 + e.3 - 1)
            .max()
            .unwrap_or(lowest);

        let mut log = self.store.log(job.id)?;
        let mut transcripts = Vec::new();
        for (done, &(i, _, _, parts)) in episodes.iter().enumerate() {
            {
                let mut state = self.lock();
                state
                    .activity
                    .retain(|a| (a.job, a.stage) != (job.id, Stage::Match));
                state.activity.push(Activity {
                    job: job.id,
                    title: titles[i].index,
                    stage: Stage::Match,
                    percent: done as f32 / episodes.len() as f32 * 100.0,
                    eta_seconds: None,
                });
            }
            transcripts.push(dialogue::transcribe(
                &self.config,
                &listen.model,
                &listen.language,
                &titles[i],
                parts.into(),
                &mut log,
                &cancelled,
            )?);
        }

        let candidates: Vec<u16> = if media.season == Some(season) && !media.episodes.is_empty() {
            media.episodes.iter().map(|e| e.number).collect()
        } else {
            // Asking for one that doesn't exist costs no download.
            (1..=highest.saturating_add(6).max(30)).collect()
        };
        let filed: Vec<u16> = job
            .wanted()
            .filter(|t| t.state == TitleState::Filed)
            .filter_map(|t| match t.assignment {
                Assignment::Episode { number, .. } => Some(number),
                _ => None,
            })
            .collect();
        let disc: Vec<u16> = episodes.iter().map(|e| e.2).collect();
        let mut allowed = episodes.len() * 2 + 8;
        let mut matcher = Matcher::new(&transcripts);
        let mut session = Session::default();
        let mut found = vec![None; episodes.len()];
        let mut tried = filed;
        let mut trouble = None;
        let mut compared = 0;
        while found.iter().any(Option::is_none)
            && let Some(number) = dialogue::next_to_compare(&candidates, &tried, &disc, &found)
        {
            tried.push(number);
            if cancelled() {
                return Err(Cancelled.into());
            }
            if subtitles.costs(media, season, number) {
                if allowed == 0 {
                    break;
                }
                allowed -= 1;
            }
            match subtitles.get(&mut session, media, season, number) {
                Ok(Some(text)) => {
                    matcher.add_episode(number, &text);
                    compared += 1;
                    found = matcher.matches();
                }
                Ok(None) => {}
                Err(e) => {
                    let out = e.is::<OutOfDownloads>();
                    trouble = Some(format!("{e:#}."));
                    if out || compared == 0 {
                        break;
                    }
                }
            }
        }

        write!(log, "{}", matcher.report())?;

        let mut notes = Vec::new();
        let mut changed = Vec::new();
        // Titles that couldn't be placed keep their number unless another was
        // matched to it; then they get one that's free.
        let mut free: Vec<u16> = episodes.iter().map(|e| e.2).collect();
        free.retain(|n| !found.contains(&Some(*n)));
        let mut numbers = found.clone();
        for keep in [true, false] {
            for (e, number) in episodes.iter().zip(&mut numbers) {
                if number.is_some() || (keep && !free.contains(&e.2)) {
                    continue;
                }
                let pick = if keep {
                    Some(e.2)
                } else {
                    free.first().copied()
                };
                free.retain(|n| Some(*n) != pick);
                *number = pick;
            }
        }
        for ((&(i, _, before, parts), found), number) in episodes.iter().zip(&found).zip(numbers) {
            let title = &mut titles[i];
            let number = number.unwrap_or(before);
            title.sure = found.is_some();
            title.assignment = Assignment::Episode {
                season,
                number,
                last: (parts > 1).then(|| number + parts - 1),
            };
            if number != before {
                changed.push(format!("title {} from {before} to {number}", title.index));
            }
        }
        if !changed.is_empty() {
            notes.push(format!(
                "Listening changed the episode of {}.",
                changed.join(", ")
            ));
        }
        let unsure = found.iter().filter(|f| f.is_none()).count();
        if unsure > 0 {
            notes.push(if compared == 0 {
                "There were no subtitles to compare with.".to_owned()
            } else {
                format!("Listening couldn't place {unsure} of them (marked ?).")
            });
            notes.extend(trouble);
        }
        Ok((titles, notes))
    }

    /// Whether to listen to a job's episodes: some numbers are only guesses,
    /// and it's set up to.
    fn wants_check(&self, job: &Job) -> bool {
        self.subtitles.is_some()
            && job
                .wanted()
                .any(|t| !t.sure && matches!(t.assignment, Assignment::Episode { .. }))
    }

    fn filed(&self, id: u32, index: u32, path: PathBuf) {
        self.update_title(id, index, |t| {
            t.state = TitleState::Filed;
            t.rip = None;
            t.encode = None;
            t.filed = Some(path);
        });
        _ = fs::remove_dir_all(self.staging(id).join(format!("title-{index}")));
        self.finish(id);
    }

    /// Tidies up and says so, if that was the last of a job.
    fn finish(&self, id: u32) {
        let Ok(job) = self.job(id) else {
            return;
        };
        if job.stage() != Stage::Done {
            return;
        }
        _ = fs::remove_dir_all(self.staging(id));
        let left_out: Vec<_> = job
            .titles
            .iter()
            .filter(|t| t.left_out.is_some())
            .map(|t| t.index.to_string())
            .collect();
        let message = if left_out.is_empty() {
            "in the library".to_owned()
        } else {
            format!("in the library, without title {}", left_out.join(", "))
        };
        self.notifier.send(&job.name(), &message);
    }

    /// Deletes a cancelled job's files, once nothing is using them.
    fn clean_up(&self, id: u32) {
        let busy = self.lock().activity.iter().any(|a| a.job == id);
        if !busy {
            _ = fs::remove_dir_all(self.staging(id));
        }
    }

    // ---- Identifying ------------------------------------------------------

    fn identify_disc(&self, disc: &Disc, titles: &mut [Title]) -> Identity {
        if let Some(found) = self.index.identify(titles, self.config.min_title_seconds) {
            let mut media = found.media;
            // The whole season, for when an episode needs correcting.
            if let (Some(lookup), Some(season)) = (&self.lookup, media.season) {
                match lookup.season(media.tmdb, media.imdb.as_deref(), season) {
                    Ok(episodes) if !episodes.is_empty() => media.episodes = episodes,
                    Ok(_) => {}
                    Err(e) => warn!("{e:#}"),
                }
            }
            return Identity {
                notes: vec![format!(
                    "TheDiscDb knows this disc: {}, {}.",
                    media.full_name(),
                    found.disc
                )],
                media: Some(media),
                candidates: vec![],
            };
        }

        let mut label = guess::label(&disc.name);
        let volume = guess::label(&disc.label);
        if label.name.is_empty() {
            label.name = volume.name;
        }
        label.season = label.season.or(volume.season);
        label.disc = label.disc.or(volume.disc);
        let kind = guess::kind(&label, titles);

        let mut out = Identity::default();
        if label.name.is_empty() {
            out.notes
                .push("The disc has no name. Search for what it is.".into());
            return out;
        }
        match self.best_match(kind, &label.name, titles) {
            Ok((best, candidates, note)) => {
                out.candidates = candidates;
                out.notes.extend(note);
                let season = (kind == MediaKind::Show).then(|| label.season.unwrap_or(1));
                if season.is_some() && label.season.is_none() {
                    out.notes
                        .push("The disc doesn't say which season it is; 1 is a guess.".into());
                }
                let media = match best {
                    Some(c) => self.media(&c, season),
                    None => Media {
                        kind,
                        title: label.name.clone(),
                        year: None,
                        tmdb: None,
                        imdb: None,
                        season,
                        episodes: vec![],
                    },
                };
                let first = self.first_episode(&media, label.disc);
                out.notes.extend(guess::assign(titles, &media, first));
                out.media = Some(media);
            }
            Err(e) => out.notes.push(format!("Couldn't look it up: {e:#}")),
        }
        out
    }

    /// Searches for a disc's name. Of several with that very name, a movie
    /// as long as the disc's longest title wins.
    #[allow(clippy::type_complexity)]
    fn best_match(
        &self,
        kind: MediaKind,
        name: &str,
        titles: &[Title],
    ) -> Result<(Option<Candidate>, Vec<Candidate>, Option<String>)> {
        let Some(lookup) = &self.lookup else {
            let note = "No TMDb or OMDb key is set, so this is only the disc's own name.";
            return Ok((None, vec![], Some(note.into())));
        };
        let candidates = lookup.search(kind, name, None)?;
        let Some(top) = candidates.first().cloned() else {
            let note = format!("{} has nothing called \"{name}\".", lookup.name());
            return Ok((None, candidates, Some(note)));
        };
        let wanted = guess::normalize(name);
        let same: Vec<_> = candidates
            .iter()
            .filter(|c| guess::normalize(&c.title) == wanted)
            .cloned()
            .collect();
        let (best, note) = match &same[..] {
            [] => (
                top,
                Some(format!("\"{name}\" isn't an exact match. Check the title.")),
            ),
            [one] => (one.clone(), None),
            [first, ..] => {
                let minutes = titles.iter().map(|t| t.seconds).max().unwrap_or(0) / 60;
                let fits = |c: &&Candidate| {
                    kind == MediaKind::Movie
                        && lookup
                            .runtime(c)
                            .ok()
                            .flatten()
                            .is_some_and(|m| m.abs_diff(minutes) <= 3)
                };
                let fitting: Vec<_> = same.iter().take(5).filter(fits).collect();
                match fitting[..] {
                    [one] => (one.clone(), None),
                    _ => (
                        first.clone(),
                        Some(format!(
                            "{} titles have this name. Check the year.",
                            same.len()
                        )),
                    ),
                }
            }
        };
        Ok((Some(best), candidates, note))
    }

    fn media(&self, candidate: &Candidate, season: Option<u16>) -> Media {
        let episodes = match (&self.lookup, season) {
            (Some(lookup), Some(season)) => lookup
                .season(candidate.tmdb, candidate.imdb.as_deref(), season)
                .unwrap_or_else(|e| {
                    warn!("{e:#}");
                    vec![]
                }),
            _ => vec![],
        };
        Media {
            kind: candidate.kind,
            title: candidate.title.clone(),
            year: candidate.year,
            tmdb: candidate.tmdb,
            imdb: candidate.imdb.clone(),
            season,
            episodes,
        }
    }

    /// The episode a disc starts with: 1 on the first disc, or one past the
    /// last on the disc before it, if that was ripped here.
    fn first_episode(&self, media: &Media, disc: Option<u16>) -> Option<u16> {
        let disc = disc?;
        if disc <= 1 {
            return Some(1);
        }
        let state = self.lock();
        let before = state.jobs.values().rev().find(|j| {
            let same = j.media.as_ref().is_some_and(|m| {
                m.season == media.season && m.kind == media.kind && m.title == media.title
            });
            let number = guess::label(&j.disc.name)
                .disc
                .or(guess::label(&j.disc.label).disc);
            same && j.decision == Decision::Approved && number == Some(disc - 1)
        })?;
        // One that was left out still has its place.
        let mut end = None;
        let mut missing = 0;
        for title in &before.titles {
            if let Assignment::Episode { number, last, .. } = title.assignment {
                let last = last.unwrap_or(number);
                if end.is_none_or(|end| last > end) {
                    (end, missing) = (Some(last), 0);
                }
            } else if let Some(Assignment::Episode { number, last, .. }) = title.left_out {
                missing += last.map_or(0, |l| l.saturating_sub(number)) + 1;
            }
        }
        end.map(|n| n + missing + 1)
    }

    // ---- Requests ---------------------------------------------------------

    pub fn snapshot(&self) -> Snapshot {
        let state = self.lock();
        Snapshot {
            version: env!("CARGO_PKG_VERSION").into(),
            drives: state
                .drives
                .iter()
                .map(|s| DriveInfo {
                    path: s.path.clone(),
                    state: s.state.clone(),
                })
                .collect(),
            jobs: state.jobs.values().rev().cloned().collect(),
            activity: state.activity.clone(),
        }
    }

    pub fn answer(&self, request: Request) -> Response {
        self.handle(request)
            .unwrap_or_else(|e| Response::Error(format!("{e:#}")))
    }

    /// Changes a job that's still in review.
    fn review(&self, id: u32, change: impl FnOnce(&mut Job) -> Result<()>) -> Result<Response> {
        self.update(id, |job| {
            ensure!(
                job.decision == Decision::Review,
                "job {id} isn't in review any more"
            );
            change(job)
        })?;
        Ok(Response::Ok)
    }

    fn handle(&self, request: Request) -> Result<Response> {
        match request {
            Request::Status => Ok(Response::Snapshot(self.snapshot())),
            Request::Search { kind, query, year } => {
                let lookup = self
                    .lookup
                    .as_ref()
                    .context("no TMDb or OMDb key is set, so there's nothing to search")?;
                Ok(Response::Candidates(lookup.search(kind, &query, year)?))
            }
            Request::Identify {
                job,
                kind,
                tmdb,
                imdb,
                title,
                year,
                season,
                first_episode,
            } => {
                let season = (kind == MediaKind::Show).then(|| season.unwrap_or(1));
                let known = self
                    .lookup
                    .as_ref()
                    .filter(|l| l.knows(tmdb, imdb.as_deref()));
                let media = match (known, title) {
                    (Some(lookup), _) => {
                        self.media(&lookup.by_id(kind, tmdb, imdb.as_deref())?, season)
                    }
                    // An id only the other service knows is still its id.
                    (None, Some(title)) if !title.trim().is_empty() => Media {
                        kind,
                        title: title.trim().into(),
                        year,
                        tmdb,
                        imdb,
                        season,
                        episodes: vec![],
                    },
                    _ => bail!("give a title, or an id that can be looked up"),
                };
                let disc = self.job(job)?.disc;
                let number = guess::label(&disc.name)
                    .disc
                    .or(guess::label(&disc.label).disc);
                let first = first_episode.or_else(|| self.first_episode(&media, number));
                self.review(job, |job| {
                    job.notes = guess::assign(&mut job.titles, &media, first);
                    job.media = Some(media);
                    Ok(())
                })
            }
            Request::Assign {
                job,
                title,
                assignment,
            } => self.update(job, |job| {
                let stage = job.stage();
                ensure!(
                    matches!(stage, Stage::Review | Stage::Confirm),
                    "job {} isn't in review any more",
                    job.id
                );
                let title = job
                    .titles
                    .iter_mut()
                    .find(|t| t.index == title)
                    .with_context(|| format!("there's no title {title}"))?;
                ensure!(
                    stage == Stage::Review || title.state != TitleState::Pending,
                    "title {} wasn't ripped",
                    title.index
                );
                title.assignment = assignment;
                title.left_out = None;
                title.sure = true;
                Ok(Response::Ok)
            }),
            Request::KeepOriginal { job, keep } => {
                let kind = self.job(job)?.disc.kind;
                ensure!(
                    keep || !self.config.encode.args(kind).is_empty(),
                    "no encoder settings are configured for {} discs",
                    kind.label()
                );
                self.review(job, |job| {
                    job.keep_original = keep;
                    Ok(())
                })
            }
            Request::Approve { job: id, replace } => {
                let checked = self.job(id)?;
                library::check(&self.config.library, &self.config.names, &checked, replace)?;
                if checked.decision == Decision::Approved {
                    self.update(id, |job| {
                        ensure!(
                            matches!(job.check, Check::Waiting | Check::Confirm),
                            "job {id} isn't waiting to be approved"
                        );
                        let same = |t: (&Title, &Title)| t.0.assignment == t.1.assignment;
                        ensure!(
                            job.titles.iter().zip(&checked.titles).all(same),
                            "job {id} just changed; look again"
                        );
                        job.check = Check::Settled;
                        job.replace |= replace;
                        job.notes.clear();
                        Ok(())
                    })?;
                    return Ok(Response::Ok);
                }
                let listen = self.wants_check(&checked);
                self.review(id, |job| {
                    ensure!(*job == checked, "job {id} just changed; look again");
                    job.decision = Decision::Approved;
                    job.check = if listen {
                        Check::Waiting
                    } else {
                        Check::NotNeeded
                    };
                    job.replace = replace;
                    Ok(())
                })
            }
            Request::Retry { job, rip } => {
                let busy = self.lock().activity.iter().any(|a| a.job == job);
                ensure!(!rip || !busy, "job {job} is busy; try once it stops");
                self.update(job, |job| {
                    if job.decision == Decision::Cancelled {
                        job.decision = Decision::Review;
                        return Ok(());
                    }
                    if job.failure().is_none() {
                        ensure!(bring_back(job), "nothing in job {} failed", job.id);
                        let guessed = |t: &Title| {
                            t.state != TitleState::Filed
                                && !t.sure
                                && matches!(t.assignment, Assignment::Episode { .. })
                        };
                        if self.subtitles.is_some() && job.wanted().any(guessed) {
                            job.check = Check::Waiting;
                        }
                        return Ok(());
                    }
                    for title in &mut job.titles {
                        if title.error.take().is_some() && rip {
                            title.state = TitleState::Pending;
                            title.rip = None;
                            title.encode = None;
                        }
                    }
                    Ok(())
                })?;
                Ok(Response::Ok)
            }
            Request::Skip { job: id, title } => {
                let mut state = self.lock();
                let busy: Vec<u32> = state
                    .activity
                    .iter()
                    .filter(|a| a.job == id)
                    .map(|a| a.title)
                    .collect();
                let job = state
                    .jobs
                    .get_mut(&id)
                    .with_context(|| format!("there's no job {id}"))?;
                ensure!(
                    job.decision == Decision::Approved,
                    "job {id} hasn't been started"
                );
                let failed = |t: &Title| {
                    t.wanted() && t.error.is_some() && title.is_none_or(|index| index == t.index)
                };
                ensure!(
                    job.titles.iter().any(failed),
                    "only a title that failed can be skipped now"
                );
                ensure!(
                    !job.titles
                        .iter()
                        .any(|t| failed(t) && busy.contains(&t.index)),
                    "it's being tried again right now"
                );
                ensure!(
                    job.wanted().any(|t| !failed(t)),
                    "that would leave nothing; cancel job {id} instead"
                );
                for t in job.titles.iter_mut().filter(|t| failed(t)) {
                    t.left_out = Some(std::mem::take(&mut t.assignment));
                    t.error = None;
                }
                self.save(job);
                drop(state);
                self.finish(id);
                Ok(Response::Ok)
            }
            Request::Listen { job } => {
                ensure!(self.subtitles.is_some(), "listening isn't set up");
                self.update(job, |job| {
                    ensure!(
                        job.stage() == Stage::Confirm,
                        "job {} isn't waiting for its episode numbers",
                        job.id
                    );
                    job.check = Check::Waiting;
                    job.notes.clear();
                    Ok(Response::Ok)
                })
            }
            Request::Cancel { job: id } => {
                self.update(id, |job| {
                    ensure!(
                        !matches!(job.stage(), Stage::Done | Stage::Cancelled),
                        "job {id} is already over"
                    );
                    job.decision = Decision::Cancelled;
                    for title in &mut job.titles {
                        if let Some(was) = title.left_out.take() {
                            title.assignment = was;
                        }
                        title.error = None;
                        title.rip = None;
                        title.encode = None;
                        if title.state != TitleState::Filed {
                            title.state = TitleState::Pending;
                        }
                    }
                    Ok(())
                })?;
                self.clean_up(id);
                Ok(Response::Ok)
            }
            Request::Remove { job: id } => {
                let mut state = self.lock();
                let stage = state
                    .jobs
                    .get(&id)
                    .with_context(|| format!("there's no job {id}"))?
                    .stage();
                ensure!(
                    matches!(stage, Stage::Done | Stage::Cancelled),
                    "cancel job {id} first"
                );
                self.store.remove(id)?;
                state.jobs.remove(&id);
                Ok(Response::Ok)
            }
            Request::Eject { drive } => self.ask_drive(drive.as_deref(), |s| s.eject = true),
            Request::Rescan { drive } => self.ask_drive(drive.as_deref(), |s| s.rescan = true),
            Request::Log { job, lines } => {
                self.job(job)?;
                Ok(Response::Log(self.store.tail(job, lines)?))
            }
        }
    }

    fn ask_drive(&self, path: Option<&Path>, ask: impl FnOnce(&mut Slot)) -> Result<Response> {
        let mut state = self.lock();
        let index = match path {
            Some(path) => state
                .drives
                .iter()
                .position(|s| s.path == path)
                .with_context(|| format!("{} isn't one of the drives", path.display()))?,
            None => 0,
        };
        let ripping = match state.drives[index].state {
            DriveState::Job { id } => state
                .activity
                .iter()
                .any(|a| a.job == id && a.stage == Stage::Rip),
            _ => false,
        };
        ensure!(!ripping, "it's ripping; cancel the job first");
        ask(&mut state.drives[index]);
        self.changed.notify_all();
        Ok(Response::Ok)
    }
}

/// Reads `Encoding: task 1 of 2, 31.25 % (...)`.
/// Wants the titles again that a job went on without. If there were any,
/// returns true.
fn bring_back(job: &mut Job) -> bool {
    let mut any = false;
    for i in 0..job.titles.len() {
        let Some(mut was) = job.titles[i].left_out.take() else {
            continue;
        };
        any = true;
        // The others may have turned out to be other episodes since, so go by
        // the one before it, or else the one after.
        if let Assignment::Episode {
            season,
            number,
            last,
        } = &mut was
            && !job.titles[i].sure
        {
            let more = last.map_or(0, |l| l.saturating_sub(*number));
            let episode = |t: &Title| match t.assignment {
                Assignment::Episode {
                    season: s,
                    number,
                    last,
                } if s == *season => Some((number, last.unwrap_or(number))),
                _ => None,
            };
            let before = job.titles[..i].iter().rev().find_map(episode);
            let after = job.titles[i + 1..].iter().find_map(episode);
            if let Some((_, end)) = before {
                *number = end.saturating_add(1);
            } else if let Some((start, _)) = after {
                *number = start.saturating_sub(more + 1).max(1);
            }
            *last = last.map(|_| number.saturating_add(more));
        }
        job.titles[i].assignment = was;
    }
    any
}

fn encode_progress(line: &str) -> Option<f32> {
    let rest = line.trim().strip_prefix("Encoding: task ")?;
    let (task, rest) = rest.split_once(" of ")?;
    let (tasks, rest) = rest.split_once(", ")?;
    let percent: f32 = rest.split_once(" %")?.0.trim().parse().ok()?;
    let (task, tasks): (f32, f32) = (task.parse().ok()?, tasks.parse().ok()?);
    (tasks >= 1.0).then(|| (((task - 1.0) * 100.0 + percent) / tasks).clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests;
