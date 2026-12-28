// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Whole jobs, with shell scripts standing in for MakeMKV, HandBrake and
//! ffprobe, and a drive that's a variable.

use std::os::unix::fs::PermissionsExt;

use super::*;

struct FakeDrive(PathBuf, Arc<Mutex<Tray>>);

impl Drive for FakeDrive {
    fn path(&self) -> &Path {
        &self.0
    }
    fn tray(&self) -> Result<Tray> {
        Ok(*self.1.lock().unwrap())
    }
    fn eject(&self) -> Result<()> {
        *self.1.lock().unwrap() = Tray::Empty;
        Ok(())
    }
}

struct Rig {
    dir: tempfile::TempDir,
    tray: Arc<Mutex<Tray>>,
    daemon: Arc<Daemon>,
}

/// Prints the disc in `disc.txt`. Ripping writes the title's length to a
/// file, which is what the fake ffprobe reads back.
const MAKEMKV: &str = r#"#!/bin/sh
here=$(dirname "$0")
echo "$@" >> "$here/calls"
case "$*" in
*" info "*) cat "$here/disc.txt" ;;
*" mkv "*)
    for last; do prev=$index; index=$out; out=$last; done
    [ -e "$here/hang" ] && sleep 60
    if [ -e "$here/scratched-$index" ]; then
        echo 'MSG:5003,0,2,"Failed to save title","x","y"'
        exit 0
    fi
    echo 'PRGV:100,32768,65536'
    cat "$here/length-$index" > "$out/x_t0$index.mkv"
    ;;
esac
"#;

/// "Transcribes" with a file named after the title: the rip's folder says
/// which it is.
const FFMPEG: &str = r#"#!/bin/sh
here=$(dirname "$0")
echo "$@" >> "$here/ffmpeg-calls"
for last; do :; done
echo "$last" | sed 's/.*title-\([0-9]*\).*/\1/' > "$last"
"#;

const WHISPER: &str = r#"#!/bin/sh
here=$(dirname "$0")
for last; do :; done
[ -e "$here/deaf" ] && exit 1
cat "$here/said-$(cat "$last")"
"#;

const HANDBRAKE: &str = r#"#!/bin/sh
here=$(dirname "$0")
[ -e "$here/no-gpu" ] && exit 3
printf 'Encoding: task 1 of 1, 50.00 %%\r'
if [ -e "$here/short" ]; then echo 10 > "$4"; else cat "$2" > "$4"; fi
"#;

const FFPROBE: &str = "#!/bin/sh\nfor f; do :; done\ncat \"$f\"\n";

/// Three episodes and an extra, on disc 1 of season 2.
const SHOW: &str = r#"CINFO:1,6206,"DVD disc"
CINFO:32,0,"SOME_SHOW_S2_D1"
TINFO:0,9,0,"0:42:00"
TINFO:0,11,0,"1000"
TINFO:0,16,0,"01"
TINFO:1,9,0,"0:43:00"
TINFO:1,11,0,"1001"
TINFO:1,16,0,"02"
TINFO:2,9,0,"0:42:30"
TINFO:2,11,0,"1002"
TINFO:2,16,0,"03"
TINFO:3,9,0,"0:06:00"
TINFO:3,11,0,"50"
TINFO:3,16,0,"04"
"#;

impl Rig {
    fn new(settings: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for (name, script) in [
            ("makemkvcon", MAKEMKV),
            ("HandBrakeCLI", HANDBRAKE),
            ("ffprobe", FFPROBE),
            ("ffmpeg", FFMPEG),
            ("whisper", WHISPER),
        ] {
            fs::write(at(name), script).unwrap();
            fs::set_permissions(at(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(at("disc.txt"), SHOW).unwrap();
        for (index, seconds) in [2520, 2580, 2550, 360].iter().enumerate() {
            fs::write(at(&format!("length-{index}")), seconds.to_string()).unwrap();
        }
        fs::create_dir(at("Movies")).unwrap();
        fs::create_dir(at("Shows")).unwrap();
        let tray = Arc::new(Mutex::new(Tray::Empty));
        let daemon = Self::boot(dir.path(), settings, &tray);
        Self { dir, tray, daemon }
    }

    fn boot(dir: &Path, settings: &str, tray: &Arc<Mutex<Tray>>) -> Arc<Daemon> {
        let d = dir.display();
        let listen = if dir.join("listen").exists() {
            format!("[listen]\nmodel='{d}/model'\n")
        } else {
            String::new()
        };
        let config: Config = toml::from_str(&format!(
            "state_dir='{d}/state'\nstaging_dir='{d}/staging'\ndrives=['/dev/fake']\n{settings}\n\
             [library]\nmovies='{d}/Movies'\nshows='{d}/Shows'\n\
             {listen}[tools]\nmakemkvcon='{d}/makemkvcon'\nhandbrake='{d}/HandBrakeCLI'\nffprobe='{d}/ffprobe'\nffmpeg='{d}/ffmpeg'\nwhisper='{d}/whisper'\n"
        ))
        .unwrap();
        let daemon = Daemon::new(config, Duration::from_millis(20)).unwrap();
        daemon.start(vec![Box::new(FakeDrive("/dev/fake".into(), tray.clone()))]);
        daemon
    }

    fn touch(&self, name: &str) {
        fs::write(self.dir.path().join(name), "").unwrap();
    }

    fn untouch(&self, name: &str) {
        fs::remove_file(self.dir.path().join(name)).unwrap();
    }

    fn insert(&self) {
        *self.tray.lock().unwrap() = Tray::Disc;
    }

    fn wait(&self, what: &str, done: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshot = self.daemon.snapshot();
            if done(&snapshot) {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "{what} never came: {snapshot:#?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_stage(&self, id: u32, stage: Stage) -> Job {
        self.wait(stage.label(), |s| {
            s.jobs.iter().any(|j| j.id == id && j.stage() == stage)
        });
        self.daemon.job(id).unwrap()
    }

    fn wait_failure(&self, id: u32) -> Failure {
        self.wait("failure", |s| {
            s.activity.is_empty() && s.jobs.iter().any(|j| j.id == id && j.failure().is_some())
        });
        self.daemon.job(id).unwrap().failure().unwrap().clone()
    }

    fn ok(&self, request: Request) {
        assert_eq!(self.daemon.answer(request), Response::Ok);
    }

    fn error(&self, request: Request) -> String {
        match self.daemon.answer(request) {
            Response::Error(e) => e,
            other => panic!("{other:?}"),
        }
    }

    fn approve(&self) {
        self.ok(Request::Approve {
            job: 1,
            replace: false,
        });
    }

    fn library(&self) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push(path.strip_prefix(root).unwrap().display().to_string());
                }
            }
        }
        let mut out = Vec::new();
        for root in ["Movies", "Shows"] {
            walk(self.dir.path(), &self.dir.path().join(root), &mut out);
        }
        out.sort();
        out
    }
}

#[test]
fn nothing_is_ripped_before_approval_and_then_everything_is_filed() {
    let rig = Rig::new("");
    rig.insert();
    let job = rig.wait_stage(1, Stage::Review);
    assert_eq!(job.name(), "Some Show, season 2");
    thread::sleep(Duration::from_millis(100));
    assert!(
        !fs::read_to_string(rig.dir.path().join("calls"))
            .unwrap()
            .contains(" mkv ")
    );

    rig.approve();
    rig.wait_stage(1, Stage::Done);
    assert_eq!(
        rig.library(),
        [
            "Shows/Some Show/Season 02/Some Show S02E01.mkv",
            "Shows/Some Show/Season 02/Some Show S02E02.mkv",
            "Shows/Some Show/Season 02/Some Show S02E03.mkv",
        ]
    );
    rig.wait("empty tray", |s| s.drives[0].state == DriveState::Empty);
    rig.wait("clean staging", |_| !rig.daemon.staging(1).exists());

    // The same disc again is a new job that says so.
    rig.insert();
    let again = rig.wait_stage(2, Stage::Review);
    assert!(again.notes[0].contains("as job 1"));
    assert!(
        rig.error(Request::Approve {
            job: 2,
            replace: false
        })
        .contains("already in the library")
    );
}

#[test]
fn a_bad_title_keeps_the_disc_and_only_it_is_ripped_again() {
    let rig = Rig::new("");
    rig.touch("scratched-1");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    let failure = rig.wait_failure(1);
    assert_eq!(failure.stage, Stage::Rip);
    rig.wait("the others", |_| rig.library().len() == 2);
    assert_eq!(*rig.tray.lock().unwrap(), Tray::Disc);

    rig.untouch("scratched-1");
    fs::write(rig.dir.path().join("calls"), "").unwrap();
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.wait_stage(1, Stage::Done);
    let calls = fs::read_to_string(rig.dir.path().join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1, "{calls}");
}

#[test]
fn a_bad_title_can_be_left_out_and_fetched_later() {
    let rig = Rig::new("");
    rig.touch("scratched-1");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    let skip = |title| Request::Skip { job: 1, title };
    assert!(rig.error(skip(None)).contains("hasn't been started"));
    rig.approve();
    rig.wait_failure(1);
    rig.wait("the others", |_| rig.library().len() == 2);
    assert!(
        rig.error(skip(Some(0)))
            .contains("only a title that failed")
    );
    rig.ok(skip(None));
    let job = rig.wait_stage(1, Stage::Done);
    assert!(job.titles[1].left_out.is_some());
    // Nothing holds the disc any more.
    rig.wait("empty tray", |s| s.drives[0].state == DriveState::Empty);
    rig.wait("clean staging", |_| !rig.daemon.staging(1).exists());

    // Once it's been cleaned.
    rig.untouch("scratched-1");
    fs::write(rig.dir.path().join("calls"), "").unwrap();
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.insert();
    rig.wait_stage(1, Stage::Done);
    assert_eq!(rig.library().len(), 3);
    assert!(rig.library()[1].ends_with("S02E02.mkv"));
    let calls = fs::read_to_string(rig.dir.path().join("calls")).unwrap();
    assert_eq!(calls.matches(" mkv ").count(), 1, "{calls}");
    assert!(
        rig.error(Request::Retry { job: 1, rip: false })
            .contains("nothing in job 1 failed")
    );
}

#[test]
fn everything_cannot_be_left_out() {
    let rig = Rig::new("");
    for title in 0..3 {
        rig.touch(&format!("scratched-{title}"));
    }
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig.wait("all to fail", |s| {
        s.activity.is_empty() && s.jobs[0].wanted().all(|t| t.error.is_some())
    });
    let skip = Request::Skip {
        job: 1,
        title: None,
    };
    assert!(rig.error(skip).contains("cancel job 1 instead"));
}

#[test]
fn a_failed_encode_is_retried_without_the_disc() {
    let rig = Rig::new("");
    rig.touch("no-gpu");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig.wait("eject", |s| s.drives[0].state == DriveState::Empty);
    assert_eq!(rig.wait_failure(1).stage, Stage::Encode);
    rig.untouch("no-gpu");
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.wait_stage(1, Stage::Done);
}

#[test]
fn an_encode_that_stops_early_is_caught() {
    let rig = Rig::new("");
    rig.touch("short");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    let failure = rig.wait_failure(1);
    assert!(
        failure.message.contains("0:10 long but should be"),
        "{failure:?}"
    );
    assert!(rig.library().is_empty());
}

#[test]
fn a_missing_library_is_not_made_and_is_tried_again_later() {
    let rig = Rig::new("");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    fs::remove_dir(rig.dir.path().join("Shows")).unwrap();
    rig.approve();
    let failure = rig.wait_failure(1);
    assert_eq!(failure.stage, Stage::File);
    assert!(failure.retry_at.is_some());
    fs::create_dir(rig.dir.path().join("Shows")).unwrap();
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.wait_stage(1, Stage::Done);
}

#[test]
fn a_restart_picks_up_where_it_stopped() {
    let mut rig = Rig::new("");
    rig.touch("no-gpu");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig.wait("eject", |s| s.drives[0].state == DriveState::Empty);
    rig.wait_failure(1);
    rig.untouch("no-gpu");

    // A second daemon on the same state, as after a crash.
    let empty = Arc::new(Mutex::new(Tray::Empty));
    rig.daemon = Rig::boot(rig.dir.path(), "", &empty);
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.wait_stage(1, Stage::Done);
    assert_eq!(rig.library().len(), 3);
}

/// Rips and encodes with the library away, so everything waits to be filed.
fn waiting_to_file() -> Rig {
    let rig = Rig::new("");
    fs::remove_dir(rig.dir.path().join("Shows")).unwrap();
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig.wait("filing to fail", |s| {
        s.activity.is_empty()
            && s.jobs[0].wanted().all(|t| {
                let failed = t.error.as_ref().is_some_and(|e| e.stage == Stage::File);
                t.state == TitleState::Encoded && failed
            })
    });
    rig.wait("empty tray", |s| s.drives[0].state == DriveState::Empty);
    rig
}

#[test]
fn a_damaged_encode_is_made_again_from_the_rip() {
    let rig = waiting_to_file();
    let staging = rig.daemon.staging(1);
    fs::write(staging.join("title-0/encoded.mkv"), "").unwrap();
    fs::remove_file(staging.join("title-1/encoded.mkv")).unwrap();
    fs::create_dir(rig.dir.path().join("Shows")).unwrap();
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.wait_stage(1, Stage::Done);
    let first = "Shows/Some Show/Season 02/Some Show S02E01.mkv";
    let filed = fs::read_to_string(rig.dir.path().join(first)).unwrap();
    assert_eq!(filed, "2520");
}

#[test]
fn a_damaged_rip_waits_for_the_disc() {
    let rig = waiting_to_file();
    fs::remove_dir_all(rig.daemon.staging(1).join("title-2")).unwrap();
    fs::create_dir(rig.dir.path().join("Shows")).unwrap();
    fs::write(rig.dir.path().join("calls"), "").unwrap();
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.wait("the others", |_| rig.library().len() == 2);
    rig.wait_stage(1, Stage::Rip);
    rig.insert();
    rig.wait_stage(1, Stage::Done);
    let calls = fs::read_to_string(rig.dir.path().join("calls")).unwrap();
    assert_eq!(calls.matches(" mkv ").count(), 1, "{calls}");
}

#[test]
fn a_retry_can_start_over_from_the_disc() {
    let rig = Rig::new("");
    rig.touch("no-gpu");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig.wait("all to fail", |s| {
        s.activity.is_empty() && s.jobs[0].wanted().all(|t| t.error.is_some())
    });
    rig.wait("empty tray", |s| s.drives[0].state == DriveState::Empty);
    rig.untouch("no-gpu");
    rig.ok(Request::Retry { job: 1, rip: true });
    assert_eq!(rig.daemon.job(1).unwrap().stage(), Stage::Rip);
    rig.insert();
    rig.wait_stage(1, Stage::Done);
}

#[test]
fn a_crash_after_filing_does_not_stop_the_job() {
    let mut rig = waiting_to_file();
    // As if title 0 had arrived, and the power went before that was saved.
    let folder = rig.dir.path().join("Shows/Some Show/Season 02");
    fs::create_dir_all(&folder).unwrap();
    let encoded = rig.daemon.staging(1).join("title-0/encoded.mkv");
    fs::copy(encoded, folder.join("Some Show S02E01.mkv")).unwrap();
    let empty = Arc::new(Mutex::new(Tray::Empty));
    rig.daemon = Rig::boot(rig.dir.path(), "", &empty);
    rig.ok(Request::Retry { job: 1, rip: false });
    rig.wait_stage(1, Stage::Done);
    assert_eq!(rig.library().len(), 3);
}

/// A disc whose titles 0, 1 and 2 are really the given episodes, with
/// subtitles for every episode of the season but `missing`.
fn listening(really: [u16; 3], missing: &[u16]) -> Rig {
    listening_on(Rig::new(""), really, missing)
}

fn listening_on(mut rig: Rig, really: [u16; 3], missing: &[u16]) -> Rig {
    rig.touch("listen");
    let say = |n: u16, from, to| dialogue::tests::dialogue(n.into(), 3000)[from..to].join(" ");
    for (title, number) in really.iter().enumerate() {
        let path = rig.dir.path().join(format!("said-{title}"));
        fs::write(path, say(*number, 500, 1300)).unwrap();
    }
    let folder = rig.dir.path().join("state/subtitles/Some Show");
    fs::create_dir_all(&folder).unwrap();
    for number in (1..=9).filter(|n| !missing.contains(n)) {
        let path = folder.join(format!("S02E0{number}.srt"));
        fs::write(path, say(number, 0, 3000)).unwrap();
    }
    rig.daemon = Rig::boot(rig.dir.path(), "", &rig.tray);
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig
}

fn episode_numbers(job: &Job) -> Vec<u16> {
    job.titles
        .iter()
        .filter_map(|t| match t.assignment {
            Assignment::Episode { number, .. } => Some(number),
            _ => None,
        })
        .collect()
}

#[test]
fn right_numbers_are_filed_without_asking_again() {
    let rig = listening([1, 2, 3], &[]);
    let job = rig.wait_stage(1, Stage::Done);
    assert_eq!(job.check, Check::Settled);
    assert_eq!(rig.library().len(), 3);
}

#[test]
fn wrong_numbers_are_put_right_and_wait() {
    // In another order, and one from further on in the season.
    let rig = listening([3, 1, 6], &[]);
    let job = rig.wait_stage(1, Stage::Confirm);
    assert_eq!(episode_numbers(&job), [3, 1, 6]);
    assert!(job.wanted().all(|t| t.sure));
    assert!(
        job.notes[0].contains("title 0 from 1 to 3"),
        "{:?}",
        job.notes
    );
    rig.wait("the encodes", |s| {
        s.jobs[0].wanted().all(|t| t.state == TitleState::Encoded)
    });
    thread::sleep(Duration::from_millis(100));
    assert!(rig.library().is_empty());
    rig.approve();
    rig.wait_stage(1, Stage::Done);
    assert_eq!(
        rig.library(),
        [
            "Shows/Some Show/Season 02/Some Show S02E01.mkv",
            "Shows/Some Show/Season 02/Some Show S02E03.mkv",
            "Shows/Some Show/Season 02/Some Show S02E06.mkv",
        ]
    );
}

#[test]
fn a_disc_from_the_end_of_the_season_is_found() {
    let rig = listening([7, 8, 9], &[]);
    let job = rig.wait_stage(1, Stage::Confirm);
    assert_eq!(episode_numbers(&job), [7, 8, 9]);
    assert!(job.wanted().all(|t| t.sure));
}

#[test]
fn a_job_can_be_listened_to_again() {
    let rig = listening([1, 2, 3], &[1, 2, 3]);
    let job = rig.wait_stage(1, Stage::Confirm);
    assert!(job.wanted().all(|t| !t.sure));
    // As when more subtitles can be downloaded the next day.
    for number in 1..=3u16 {
        let path = format!("state/subtitles/Some Show/S02E0{number}.srt");
        let text = dialogue::tests::dialogue(number.into(), 3000).join(" ");
        fs::write(rig.dir.path().join(path), text).unwrap();
    }
    rig.ok(Request::Listen { job: 1 });
    rig.wait_stage(1, Stage::Done);
    let log = fs::read_to_string(rig.dir.path().join("state/logs/1.log")).unwrap();
    assert!(log.contains("runs: episode 1 "), "{log}");
    assert!(
        rig.error(Request::Listen { job: 1 })
            .contains("isn't waiting")
    );
}

#[test]
fn the_others_are_told_apart_without_the_one_that_failed() {
    let rig = Rig::new("");
    rig.touch("scratched-1");
    let rig = listening_on(rig, [7, 8, 9], &[]);
    assert_eq!(rig.wait_failure(1).stage, Stage::Rip);
    rig.ok(Request::Skip {
        job: 1,
        title: Some(1),
    });
    let job = rig.wait_stage(1, Stage::Confirm);
    assert_eq!(episode_numbers(&job), [7, 9]);
    rig.approve();
    rig.wait_stage(1, Stage::Done);

    // It comes back between them, and only it is listened to.
    rig.untouch("scratched-1");
    rig.wait("empty tray", |s| s.drives[0].state == DriveState::Empty);
    rig.ok(Request::Retry { job: 1, rip: false });
    assert_eq!(episode_numbers(&rig.daemon.job(1).unwrap()), [7, 8, 9]);
    rig.insert();
    let job = rig.wait_stage(1, Stage::Done);
    assert_eq!(job.check, Check::Settled);
    assert_eq!(rig.library().len(), 3);
}

#[test]
fn what_cannot_be_placed_is_asked_about() {
    let rig = listening([2, 1, 3], &[3]);
    let job = rig.wait_stage(1, Stage::Confirm);
    assert_eq!(episode_numbers(&job), [2, 1, 3]);
    let sure: Vec<bool> = job.wanted().map(|t| t.sure).collect();
    assert_eq!(sure, [true, true, false]);
    assert!(job.notes[1].contains("couldn't place 1"), "{:?}", job.notes);
    // Numbers can still be changed, but a title that wasn't ripped can't be.
    let assign = |title, assignment| Request::Assign {
        job: 1,
        title,
        assignment,
    };
    rig.ok(assign(2, Assignment::Skip));
    let extra = Assignment::Extra { name: "x".into() };
    assert!(rig.error(assign(3, extra)).contains("wasn't ripped"));
    rig.approve();
    rig.wait_stage(1, Stage::Done);
    assert_eq!(rig.library().len(), 2);
}

#[test]
fn unplaced_titles_never_share_a_number() {
    // Title 1 takes title 2's number; neither of the others is placed.
    let rig = listening([1, 3, 2], &[1, 2]);
    let job = rig.wait_stage(1, Stage::Confirm);
    assert_eq!(episode_numbers(&job), [1, 3, 2]);
}

#[test]
fn without_subtitles_the_numbers_are_asked_about() {
    let rig = listening([1, 2, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let job = rig.wait_stage(1, Stage::Confirm);
    assert!(job.notes[0].contains("no subtitles"), "{:?}", job.notes);
    assert_eq!(episode_numbers(&job), [1, 2, 3]);
    rig.approve();
    rig.wait_stage(1, Stage::Done);
}

#[test]
fn a_failure_to_listen_does_not_stop_the_job() {
    let rig = listening([1, 2, 3], &[]);
    rig.touch("deaf");
    let job = rig.wait("a decision", |s| {
        matches!(s.jobs[0].stage(), Stage::Confirm | Stage::Done)
    });
    if job.jobs[0].stage() == Stage::Confirm {
        assert!(job.jobs[0].notes[0].contains("whisper failed"));
        rig.approve();
    }
    rig.wait_stage(1, Stage::Done);
}

#[test]
fn cancelling_stops_the_rip_ejects_and_cleans_up() {
    let rig = Rig::new("");
    rig.touch("hang");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig.wait("ripping", |s| !s.activity.is_empty());
    assert!(rig.error(Request::Eject { drive: None }).contains("cancel"));
    rig.ok(Request::Cancel { job: 1 });
    rig.wait("empty tray", |s| {
        s.activity.is_empty() && s.drives[0].state == DriveState::Empty
    });
    rig.wait("clean staging", |_| !rig.daemon.staging(1).exists());
    rig.ok(Request::Remove { job: 1 });
    assert!(rig.daemon.snapshot().jobs.is_empty());
}

#[test]
fn a_review_can_be_corrected() {
    let rig = Rig::new("");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    let identify = |kind, season, first_episode| Request::Identify {
        job: 1,
        kind,
        tmdb: None,
        imdb: None,
        title: Some("Right Show".into()),
        year: Some(2004),
        season,
        first_episode,
    };
    rig.ok(identify(MediaKind::Show, Some(3), Some(5)));
    rig.ok(Request::KeepOriginal { job: 1, keep: true });
    rig.ok(Request::Assign {
        job: 1,
        title: 3,
        assignment: Assignment::Extra {
            name: "Bloopers".into(),
        },
    });
    rig.ok(Request::Assign {
        job: 1,
        title: 1,
        assignment: Assignment::Episode {
            season: 3,
            number: 5,
            last: None,
        },
    });
    assert!(
        rig.error(Request::Approve {
            job: 1,
            replace: false
        })
        .contains("titles 0 and 1 would both be")
    );
    rig.ok(Request::Assign {
        job: 1,
        title: 1,
        assignment: Assignment::Skip,
    });
    // With no encoder needed, a missing GPU doesn't matter.
    rig.touch("no-gpu");
    rig.approve();
    rig.wait_stage(1, Stage::Done);
    assert_eq!(
        rig.library(),
        [
            "Shows/Right Show (2004)/Season 03/Right Show (2004) S03E05.mkv",
            "Shows/Right Show (2004)/Season 03/Right Show (2004) S03E07.mkv",
            "Shows/Right Show (2004)/extras/Bloopers.mkv",
        ]
    );
    assert!(
        rig.error(identify(MediaKind::Movie, None, None))
            .contains("isn't in review")
    );
}

#[test]
fn the_second_disc_starts_where_the_first_ended() {
    let rig = Rig::new("");
    rig.insert();
    rig.wait_stage(1, Stage::Review);
    rig.approve();
    rig.wait_stage(1, Stage::Done);
    rig.wait("empty tray", |s| s.drives[0].state == DriveState::Empty);
    fs::write(rig.dir.path().join("disc.txt"), SHOW.replace("_D1", "_D2")).unwrap();
    rig.insert();
    let job = rig.wait_stage(2, Stage::Review);
    assert_eq!(
        job.titles[0].assignment,
        Assignment::Episode {
            season: 2,
            number: 4,
            last: None
        }
    );
}

#[test]
fn an_unreadable_disc_says_why() {
    let rig = Rig::new("");
    fs::write(
        rig.dir.path().join("disc.txt"),
        "MSG:5021,260,1,\"This application version is too old\",\"\"\n",
    )
    .unwrap();
    rig.insert();
    let s = rig.wait("failure", |s| {
        matches!(s.drives[0].state, DriveState::Failed { .. })
    });
    assert!(format!("{:?}", s.drives[0].state).contains("key has expired"));
    fs::write(rig.dir.path().join("disc.txt"), SHOW).unwrap();
    rig.ok(Request::Rescan { drive: None });
    rig.wait_stage(1, Stage::Review);
}

#[test]
fn a_known_disc_needs_no_guessing() {
    let index = tempfile::NamedTempFile::new().unwrap();
    fs::write(
        index.path(),
        "D\tshow\t7\t2004\tSome Show\tSeason 2 Disc 1\n\
         T\t01\t2520\t1000\t2.3\tThird\nT\t02\t2580\t1001\t2.1\tFirst\n\
         T\t03\t2550\t1002\t2.2\tSecond\nT\t04\t360\t50\textra\tBloopers\n",
    )
    .unwrap();
    let rig = Rig::new(&format!("disc_index='{}'", index.path().display()));
    rig.insert();
    let job = rig.wait_stage(1, Stage::Review);
    assert!(job.notes[0].starts_with("TheDiscDb knows this disc"));
    rig.approve();
    rig.wait_stage(1, Stage::Done);
    assert_eq!(
        rig.library()[0],
        "Shows/Some Show (2004) [tmdbid-7]/Season 02/Some Show (2004) S02E01 - First.mkv"
    );
}

#[test]
fn encoder_progress() {
    assert_eq!(
        encode_progress("Encoding: task 1 of 1, 31.25 %"),
        Some(31.25)
    );
    assert_eq!(
        encode_progress("Encoding: task 2 of 2, 50.00 % (97.03 fps, avg 97.03 fps, ETA 00h01m02s)"),
        Some(75.0)
    );
    assert_eq!(encode_progress("Muxing: this may take awhile..."), None);
}
