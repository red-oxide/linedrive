// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Tells episodes apart by what's said in them.
//!
//! A few minutes of each title are transcribed with whisper.cpp and compared
//! with subtitles. Neither is word for word, so what's counted is runs of
//! three words: a transcript shares many with its own episode's subtitles and
//! few with any other's.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Write,
    path::Path,
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use linedrive_api::Title;

use crate::{config::Config, process};

/// How much of a title to listen to.
const LISTEN: u32 = 6 * 60;

/// How many runs only this episode has, at least, for a sure match.
const ENOUGH: f32 = 8.0;
/// What part of the transcript they have to make up.
const SHARE: f32 = 0.08;
/// How many times better than the next episode it has to fit.
const CLEAR: f32 = 3.0;

type Runs = HashSet<String>;

/// Every three words in a row.
fn runs(text: &str) -> Runs {
    let text = text.to_lowercase().replace(['\'', '’'], "");
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words.windows(3).map(|w| w.join(" ")).collect()
}

/// The spoken lines of a SubRip file.
pub fn spoken(srt: &str) -> String {
    let mut out = String::new();
    for line in srt.lines().map(str::trim) {
        let number = line.chars().all(|c| c.is_ascii_digit());
        if number || line.contains("-->") || line.contains('♪') {
            continue;
        }
        // <i>tags</i>, {\an8} and [door slams] aren't said.
        let mut depth = 0u32;
        for c in line.chars() {
            match c {
                '<' | '{' | '[' | '(' => depth += 1,
                '>' | '}' | ']' | ')' => depth = depth.saturating_sub(1),
                c if depth == 0 => out.push(c),
                _ => {}
            }
        }
        out.push('\n');
    }
    out
}

/// Which episode each transcript is from.
#[derive(Default)]
pub struct Matcher {
    transcripts: Vec<Runs>,
    episodes: Vec<(u16, Runs)>,
}

impl Matcher {
    pub fn new(transcripts: &[String]) -> Self {
        Self {
            transcripts: transcripts.iter().map(|t| runs(t)).collect(),
            episodes: vec![],
        }
    }

    pub fn add_episode(&mut self, number: u16, subtitles: &str) {
        self.episodes.push((number, runs(&spoken(subtitles))));
    }

    /// For each transcript, how well each episode fits it, best first: how
    /// many runs they share, less for runs that other episodes have too.
    fn scores(&self) -> Vec<Vec<(u16, f32)>> {
        // "I don't know" is in every episode, so it says little about which.
        let mut found_in: HashMap<&str, f32> = HashMap::new();
        for run in self.episodes.iter().flat_map(|(_, runs)| runs) {
            *found_in.entry(run).or_default() += 1.0;
        }
        self.transcripts
            .iter()
            .map(|said| {
                let mut scores: Vec<(u16, f32)> = self
                    .episodes
                    .iter()
                    .map(|(number, runs)| {
                        let shared = said.intersection(runs);
                        (*number, shared.map(|r| 1.0 / found_in[r.as_str()]).sum())
                    })
                    .collect();
                scores.sort_by(|a, b| b.1.total_cmp(&a.1));
                scores
            })
            .collect()
    }

    /// The scores in words, for the log.
    pub fn report(&self) -> String {
        let mut out = String::new();
        for (i, (said, scores)) in self.transcripts.iter().zip(self.scores()).enumerate() {
            let best: Vec<String> = scores
                .iter()
                .take(3)
                .map(|(number, score)| {
                    let share = score / said.len().max(1) as f32 * 100.0;
                    format!("episode {number} {share:.1}%")
                })
                .collect();
            out += &format!(
                "[match: transcript {} of {} runs: {}]\n",
                i + 1,
                said.len(),
                best.join(", ")
            );
        }
        out
    }

    /// The episode of each transcript, where it's beyond doubt. No two get
    /// the same one.
    pub fn matches(&self) -> Vec<Option<u16>> {
        let best: Vec<Option<(u16, f32)>> = self
            .transcripts
            .iter()
            .zip(self.scores())
            .map(|(said, scores)| {
                let (number, score) = *scores.first()?;
                let next = scores.get(1).map_or(0.0, |s| s.1);
                (score >= ENOUGH && score >= SHARE * said.len() as f32 && score >= CLEAR * next)
                    .then_some((number, score))
            })
            .collect();
        best.iter()
            .enumerate()
            .map(|(i, found)| {
                let (number, score) = (*found)?;
                let taken = best.iter().enumerate().any(|(j, other)| {
                    other.is_some_and(|(n, s)| i != j && n == number && (s, i) > (score, j))
                });
                (!taken).then_some(number)
            })
            .collect()
    }
}

/// Which of a season's episodes to compare with next. `disc` is the numbers
/// the disc's titles are thought to be, lowest first, and `found` what they
/// turned out to be so far. Downloads are scarce, so this looks where most can
/// be learned.
pub fn next_to_compare(
    season: &[u16],
    tried: &[u16],
    disc: &[u16],
    found: &[Option<u16>],
) -> Option<u16> {
    let lowest = i32::from(*disc.first()?);
    let left = season.iter().filter(|n| !tried.contains(n));
    let mut starts: Vec<i32> = disc
        .iter()
        .zip(found)
        .filter_map(|(thought, is)| Some(i32::from((*is)?) - (i32::from(*thought) - lowest)))
        .collect();
    let span = i32::from(*disc.last()?) - lowest + 1;
    if starts.is_empty() {
        // Discs hold a run of episodes, so of every `span`th episode, one is on
        // this disc. Try those first, nearest first, then the ones between.
        left.min_by_key(|&&n| {
            let from = i32::from(n) - lowest;
            let step = from.rem_euclid(span);
            let round = if step == 0 {
                0
            } else if step == span / 2 {
                1
            } else {
                2
            };
            (round, from.abs(), n)
        })
        .copied()
    } else {
        // One is found, so the others are around it.
        starts.sort_unstable();
        let start = starts[starts.len() / 2];
        left.min_by_key(|&&n| {
            let n = i32::from(n);
            ((start - n).max(n - (start + span - 1)).max(0), n)
        })
        .copied()
    }
}

/// The disc's own captions in `language`, if it has them as text. ffprobe
/// prints lines like `3,subrip,eng`.
fn pick_captions(streams: &str, language: &str) -> Option<u32> {
    streams.lines().find_map(|line| {
        let mut parts = line.trim().split(',');
        let (index, codec, tag) = (parts.next()?, parts.next()?, parts.next()?);
        (codec == "subrip" && tag.starts_with(language))
            .then(|| index.parse().ok())
            .flatten()
    })
}

/// What's said in part of a rip, from its captions or else by listening.
/// `parts` is how many episodes it holds; only the first is looked at.
pub fn transcribe(
    config: &Config,
    model: &Path,
    language: &str,
    title: &Title,
    parts: u32,
    log: &mut File,
    cancelled: &dyn Fn() -> bool,
) -> Result<String> {
    match captions(config, language, title, parts, log, cancelled) {
        Ok(Some(text)) => return Ok(text),
        Ok(None) => {}
        Err(e) if e.is::<process::Cancelled>() => return Err(e),
        // There's still the sound.
        Err(e) => writeln!(log, "[captions: {e:#}]")?,
    }
    listen(config, model, language, title, parts, log, cancelled)
}

fn captions(
    config: &Config,
    language: &str,
    title: &Title,
    parts: u32,
    log: &mut File,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let rip = title.rip.as_ref().context("its rip is gone")?;
    let streams = Command::new(&config.tools.ffprobe)
        .args(["-v", "error", "-select_streams", "s"])
        .args([
            "-show_entries",
            "stream=index,codec_name:stream_tags=language",
        ])
        .args(["-of", "csv=p=0"])
        .arg(&rip.path)
        .output()
        .context("starting ffprobe")?;
    let Some(stream) = pick_captions(&String::from_utf8_lossy(&streams.stdout), language) else {
        return Ok(None);
    };
    let srt = rip.path.with_file_name("captions.srt");
    let length = title.seconds / parts.max(1);
    let mut ffmpeg = Command::new(&config.tools.ffmpeg);
    ffmpeg
        .args(["-v", "error", "-nostdin", "-y", "-i"])
        .arg(&rip.path)
        .args(["-t", &length.to_string()])
        .args(["-map", &format!("0:{stream}"), "-f", "srt"])
        .arg(&srt);
    let stall = Duration::from_secs(config.stall_minutes * 60);
    let status = process::run(&mut ffmpeg, log, stall, cancelled, |_| true);
    let text = std::fs::read(&srt);
    _ = std::fs::remove_file(&srt);
    ensure!(status?.success(), "ffmpeg failed; see the log");
    let text = spoken(&String::from_utf8_lossy(&text?));
    // Some discs only caption signs, or have a track with next to nothing.
    let words = text.split_whitespace().count() as u32;
    Ok((words >= length / 3).then_some(text))
}

/// The audio stream to listen to: the first in `language`, or else the first.
/// ffprobe prints lines like `1,eng`.
fn pick_audio(streams: &str, language: &str) -> Option<u32> {
    let streams: Vec<(u32, &str)> = streams
        .lines()
        .filter_map(|line| {
            let (index, tag) = line.trim().split_once(',').unwrap_or((line.trim(), ""));
            Some((index.parse().ok()?, tag))
        })
        .collect();
    streams
        .iter()
        // Files say `eng` where whisper says `en`.
        .find(|(_, tag)| tag.starts_with(language))
        .or(streams.first())
        .map(|(index, _)| *index)
}

/// Transcribes six minutes of a rip.
fn listen(
    config: &Config,
    model: &Path,
    language: &str,
    title: &Title,
    parts: u32,
    log: &mut File,
    cancelled: &dyn Fn() -> bool,
) -> Result<String> {
    let rip = title.rip.as_ref().context("its rip is gone")?;
    let stall = Duration::from_secs(config.stall_minutes * 60);
    let streams = Command::new(&config.tools.ffprobe)
        .args(["-v", "error", "-select_streams", "a"])
        .args(["-show_entries", "stream=index:stream_tags=language"])
        .args(["-of", "csv=p=0"])
        .arg(&rip.path)
        .output()
        .context("starting ffprobe")?;
    let stream = pick_audio(&String::from_utf8_lossy(&streams.stdout), language)
        .context("it has no sound")?;

    // Past the opening titles, and short of the credits.
    let length = title.seconds / parts.max(1);
    let start = if length > LISTEN { length / 5 } else { 0 };
    let wav = rip.path.with_file_name("listen.wav");
    let mut ffmpeg = Command::new(&config.tools.ffmpeg);
    ffmpeg
        .args(["-v", "error", "-nostdin", "-y"])
        .args(["-ss", &start.to_string(), "-t", &LISTEN.to_string()])
        .arg("-i")
        .arg(&rip.path)
        .args(["-map", &format!("0:{stream}")])
        .args(["-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(&wav);
    let status = process::run(&mut ffmpeg, log, stall, cancelled, |_| true)?;
    ensure!(status.success(), "ffmpeg failed ({status}); see the log");

    let mut said = String::new();
    let mut whisper = Command::new(&config.tools.whisper);
    whisper
        .arg("--model")
        .arg(model)
        .args(["--language", language, "--no-timestamps", "--no-prints"])
        .arg("--file")
        .arg(&wav);
    let result = process::run(&mut whisper, log, stall, cancelled, |line| {
        said.push_str(line);
        said.push('\n');
        true
    });
    _ = std::fs::remove_file(&wav);
    let status = result?;
    ensure!(status.success(), "whisper failed ({status}); see the log");
    Ok(said)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Made-up dialogue: the same for the same seed, with the everyday
    /// phrases every episode has.
    pub fn dialogue(seed: u32, words: usize) -> Vec<String> {
        let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let mut out = Vec::new();
        while out.len() < words {
            if next() % 6 == 0 {
                out.extend(["i", "dont", "know", "what", "you", "mean"].map(str::to_owned));
            }
            // A few hundred words, some far commoner than others.
            let word = (next() % 20) * (next() % 20);
            out.push(format!("w{word}"));
        }
        out
    }

    /// What a transcript gets wrong: every `nth` word.
    fn misheard(words: &[String], nth: usize) -> String {
        words
            .iter()
            .enumerate()
            .map(|(i, w)| if i % nth == 0 { "uh" } else { w.as_str() })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn matcher(transcripts: &[String], episodes: std::ops::Range<u16>) -> Matcher {
        let mut matcher = Matcher::new(transcripts);
        for number in episodes {
            matcher.add_episode(number, &dialogue(number.into(), 3000).join(" "));
        }
        matcher
    }

    #[test]
    fn finds_episodes_through_mistakes() {
        let said = |n: u32| misheard(&dialogue(n, 3000)[700..1500], 5);
        let transcripts = [said(3), said(1), said(2)];
        let m = matcher(&transcripts, 1..9);
        assert_eq!(m.matches(), [Some(3), Some(1), Some(2)]);
    }

    #[test]
    fn does_not_guess() {
        // Its episode isn't among them, and there's one with nothing said.
        let transcripts = [
            misheard(&dialogue(50, 3000)[700..1500], 5),
            String::new(),
            "I don't know what you mean".into(),
        ];
        assert_eq!(matcher(&transcripts, 1..9).matches(), [None, None, None]);
        assert_eq!(matcher(&transcripts, 1..1).matches(), [None, None, None]);
    }

    #[test]
    fn an_episode_is_only_given_once() {
        let whole = misheard(&dialogue(4, 3000)[700..1500], 7);
        let worse = misheard(&dialogue(4, 3000)[700..1100], 5);
        let m = matcher(&[worse, whole.clone(), whole], 1..9);
        let found = m.matches();
        assert_eq!(found.iter().filter(|f| **f == Some(4)).count(), 1);
        assert_eq!(found[0], None);
    }

    #[test]
    fn subtitles_are_only_what_is_said() {
        let srt = "1\r\n00:00:01,000 --> 00:00:02,000\r\n<i>Hello</i> {\\an8}there.\r\n\r\n\
                   2\r\n00:00:03,000 --> 00:00:04,000\r\n[door slams]\r\n♪ la la ♪\r\nIt's me\r\n";
        let runs = runs(&spoken(srt));
        assert_eq!(runs.len(), 2);
        assert!(runs.contains("hello there its"));
    }

    /// Looks for a disc of episodes from `first`, thought to start at 1, and
    /// returns how many had to be compared.
    fn search(season: u16, titles: u16, first: u16) -> usize {
        let season: Vec<u16> = (1..=season).collect();
        let disc: Vec<u16> = (1..=titles).collect();
        let mut found = vec![None; disc.len()];
        let mut tried = Vec::new();
        while found.iter().any(Option::is_none) {
            let next = next_to_compare(&season, &tried, &disc, &found).unwrap();
            tried.push(next);
            if (first..first + titles).contains(&next) {
                found[usize::from(next - first)] = Some(next);
            }
        }
        tried.len()
    }

    #[test]
    fn a_later_disc_is_found_in_few_downloads() {
        // Home Improvement, season 8: 8 titles that are episodes 16 to 23.
        assert_eq!(search(28, 8, 16), 10);
        // The right guess costs nothing extra.
        assert_eq!(search(28, 8, 1), 8);
        for first in 1..=21 {
            assert!(search(28, 8, first) <= 12, "{first}");
        }
        assert_eq!(search(28, 1, 5), 5);
    }

    #[test]
    fn every_episode_is_tried_once_and_then_none() {
        let season: Vec<u16> = (1..=11).collect();
        let mut tried = Vec::new();
        while let Some(n) = next_to_compare(&season, &tried, &[3, 4, 5, 6], &[None; 4]) {
            assert!(!tried.contains(&n));
            tried.push(n);
        }
        assert_eq!(tried.len(), 11);
        assert_eq!(tried[..3], [3, 7, 11]);
        assert_eq!(next_to_compare(&season, &[], &[], &[]), None);
    }

    #[test]
    fn captions_have_to_be_text() {
        let streams = "2,dvd_subtitle,eng\n3,subrip,fre\n4,subrip,eng\n";
        assert_eq!(pick_captions(streams, "en"), Some(4));
        assert_eq!(pick_captions("2,dvd_subtitle,eng\n3,subrip\n", "en"), None);
    }

    #[test]
    fn picks_the_right_language() {
        assert_eq!(pick_audio("1,fre\n2,eng\n3,eng\n", "en"), Some(2));
        assert_eq!(pick_audio("1\n", "en"), Some(1));
        assert_eq!(pick_audio("", "en"), None);
    }
}
