// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Reads `makemkvcon --robot` output.
//!
//! Lines are `KIND:field,field,...` with strings quoted and quotes inside
//! them backslash-escaped. Attribute numbers are `AP_ItemAttributeId` in
//! MakeMKV's `apdefs.h`.

use std::collections::BTreeMap;

use linedrive_api::{Assignment, Disc, DiscKind, Title, TitleState};

mod attr {
    pub const TYPE: u32 = 1;
    pub const NAME: u32 = 2;
    pub const LANGUAGE: u32 = 4;
    pub const CODEC: u32 = 6;
    pub const CHAPTERS: u32 = 8;
    pub const DURATION: u32 = 9;
    pub const BYTES: u32 = 11;
    pub const CHANNELS: u32 = 14;
    pub const SOURCE: u32 = 16;
    pub const VIDEO_SIZE: u32 = 19;
    pub const SEGMENTS: u32 = 26;
    pub const VOLUME_NAME: u32 = 32;
}

/// Messages that mean a title wasn't saved, whatever the exit code says:
/// "failed to save title" and "failed to open disc".
const FAILED: [u32; 2] = [5003, 5010];
/// Messages about an expired key or a release too old to use.
const KEY: [u32; 3] = [5021, 5052, 5055];

#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Message {
        code: u32,
        text: String,
    },
    /// Total progress, 0 to 100.
    Progress(f32),
    Disc {
        attr: u32,
        value: String,
    },
    Title {
        title: u32,
        attr: u32,
        value: String,
    },
    Stream {
        title: u32,
        stream: u32,
        attr: u32,
        value: String,
    },
}

/// Splits a line's fields, unquoting strings.
fn fields(text: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let last = out.len() - 1;
        match c {
            '\\' if quoted => out[last].extend(chars.next()),
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(String::new()),
            c => out[last].push(c),
        }
    }
    out
}

pub fn parse(line: &str) -> Option<Line> {
    let (kind, rest) = line.split_once(':')?;
    let f = fields(rest);
    let number = |i: usize| f.get(i)?.trim().parse::<u32>().ok();
    let text = |i: usize| f.get(i).cloned();
    Some(match kind {
        "MSG" => Line::Message {
            code: number(0)?,
            text: text(3)?,
        },
        "PRGV" => {
            let (total, max) = (number(1)?, number(2)?);
            if max == 0 {
                return None;
            }
            Line::Progress((total as f32 / max as f32 * 100.0).min(100.0))
        }
        "CINFO" => Line::Disc {
            attr: number(0)?,
            value: text(2)?,
        },
        "TINFO" => Line::Title {
            title: number(0)?,
            attr: number(1)?,
            value: text(3)?,
        },
        "SINFO" => Line::Stream {
            title: number(0)?,
            stream: number(1)?,
            attr: number(2)?,
            value: text(4)?,
        },
        _ => return None,
    })
}

/// Whether a line is worth keeping in the job's log.
pub fn worth_logging(line: &str) -> bool {
    !line.starts_with("PRG") && !line.starts_with("DRV")
}

/// Gathers what `makemkvcon info` or `mkv` said.
#[derive(Debug, Default)]
pub struct Report {
    disc: BTreeMap<u32, String>,
    titles: BTreeMap<u32, BTreeMap<u32, String>>,
    streams: BTreeMap<(u32, u32), BTreeMap<u32, String>>,
    messages: Vec<(u32, String)>,
}

impl Report {
    pub fn add(&mut self, line: Line) {
        match line {
            Line::Message { code, text } => self.messages.push((code, text)),
            Line::Progress(_) => {}
            Line::Disc { attr, value } => {
                self.disc.insert(attr, value);
            }
            Line::Title { title, attr, value } => {
                self.titles.entry(title).or_default().insert(attr, value);
            }
            Line::Stream {
                title,
                stream,
                attr,
                value,
            } => {
                self.streams
                    .entry((title, stream))
                    .or_default()
                    .insert(attr, value);
            }
        }
    }

    /// What went wrong, if MakeMKV said so.
    pub fn problem(&self) -> Option<String> {
        let find = |codes: &[u32]| {
            self.messages
                .iter()
                .find(|(code, _)| codes.contains(code))
                .map(|(_, text)| text.clone())
        };
        find(&KEY)
            .map(|text| format!("MakeMKV's key has expired or its version is too old: {text}"))
            .or_else(|| find(&FAILED).map(|text| format!("MakeMKV: {text}")))
    }

    /// The last thing MakeMKV said, for failures it has no code for.
    pub fn last_words(&self) -> String {
        self.messages
            .last()
            .map_or_else(|| "it said nothing".to_owned(), |(_, text)| text.clone())
    }

    pub fn disc(&self) -> Disc {
        let get = |id| self.disc.get(&id).cloned().unwrap_or_default();
        let titles = self.titles();
        let uhd = titles.iter().any(|t| t.resolution.starts_with("3840"));
        let kind = if uhd {
            DiscKind::Uhd
        } else if get(attr::TYPE).to_lowercase().contains("blu") {
            DiscKind::Bluray
        } else {
            DiscKind::Dvd
        };
        let label = get(attr::VOLUME_NAME);
        // FNV-1a: stable between releases, unlike std's hasher.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |text: &str| {
            for byte in text.bytes().chain([0]) {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        mix(&label);
        for t in &titles {
            mix(&format!("{} {} {}", t.source, t.seconds, t.bytes));
        }
        Disc {
            kind,
            label,
            name: get(attr::NAME),
            fingerprint: format!("{hash:016x}"),
        }
    }

    pub fn titles(&self) -> Vec<Title> {
        self.titles
            .iter()
            .map(|(&index, info)| {
                let get = |id| info.get(&id).cloned().unwrap_or_default();
                let streams = || {
                    self.streams
                        .range((index, 0)..=(index, u32::MAX))
                        .map(|(_, s)| s)
                };
                let of_type = |kind: &'static str| {
                    streams().filter(move |s| s.get(&attr::TYPE).is_some_and(|t| t == kind))
                };
                Title {
                    index,
                    source: get(attr::SOURCE),
                    seconds: seconds(&get(attr::DURATION)),
                    bytes: get(attr::BYTES).parse().unwrap_or(0),
                    chapters: get(attr::CHAPTERS).parse().unwrap_or(0),
                    resolution: of_type("Video")
                        .find_map(|s| s.get(&attr::VIDEO_SIZE).cloned())
                        .unwrap_or_default(),
                    audio: of_type("Audio")
                        .map(|s| {
                            [attr::LANGUAGE, attr::CODEC, attr::CHANNELS]
                                .iter()
                                .filter_map(|a| s.get(a).map(String::as_str))
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .collect(),
                    subtitles: of_type("Subtitles").count() as u32,
                    segments: get(attr::SEGMENTS),
                    known_as: None,
                    assignment: Assignment::Skip,
                    sure: false,
                    state: TitleState::Pending,
                    error: None,
                    rip: None,
                    encode: None,
                    filed: None,
                    left_out: None,
                }
            })
            .collect()
    }
}

/// Parses `1:42:07`.
pub fn seconds(text: &str) -> u32 {
    text.split(':').fold(0u32, |total, part| {
        total
            .saturating_mul(60)
            .saturating_add(part.trim().parse().unwrap_or(0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(text: &str) -> Report {
        let mut report = Report::default();
        text.lines().filter_map(parse).for_each(|l| report.add(l));
        report
    }

    #[test]
    fn strings_may_hold_commas_and_quotes() {
        assert_eq!(
            fields(r#"5011,0,1,"Say \"hi\", friend","%1""#),
            ["5011", "0", "1", "Say \"hi\", friend", "%1"]
        );
    }

    #[test]
    fn reads_a_disc() {
        let r = report(concat!(
            "MSG:1005,0,1,\"MakeMKV started\",\"%1 started\",\"MakeMKV\"\n",
            "TCOUNT:1\n",
            "CINFO:1,6209,\"Blu-ray disc\"\nCINFO:2,0,\"Heat\"\nCINFO:32,0,\"HEAT\"\n",
            "TINFO:0,8,0,\"24\"\nTINFO:0,9,0,\"2:50:14\"\nTINFO:0,11,0,\"70000000000\"\n",
            "TINFO:0,16,0,\"00800.mpls\"\nTINFO:0,26,0,\"1,2\"\n",
            "SINFO:0,0,1,6201,\"Video\"\nSINFO:0,0,19,0,\"3840x2160\"\n",
            "SINFO:0,1,1,6202,\"Audio\"\nSINFO:0,1,4,0,\"English\"\n",
            "SINFO:0,1,6,0,\"TrueHD\"\nSINFO:0,1,14,0,\"8\"\n",
            "SINFO:0,2,1,6203,\"Subtitles\"\n",
        ));
        let disc = r.disc();
        assert_eq!((disc.kind, disc.name.as_str()), (DiscKind::Uhd, "Heat"));
        let titles = r.titles();
        assert_eq!(titles[0].seconds, 10214);
        assert_eq!(titles[0].audio, ["English TrueHD 8"]);
        assert_eq!((titles[0].chapters, titles[0].subtitles), (24, 1));
        assert_eq!(titles[0].segments, "1,2");
        assert!(r.problem().is_none());
    }

    #[test]
    fn failures_are_found_whatever_the_exit_code() {
        let r = report("MSG:5003,0,2,\"Failed to save title 3 to file x.mkv\",\"\"\n");
        assert!(r.problem().unwrap().contains("title 3"));
        let r = report("MSG:5021,260,1,\"This application version is too old.\",\"\"\n");
        assert!(r.problem().unwrap().contains("key has expired"));
    }

    #[test]
    fn junk_is_ignored() {
        for line in [
            "",
            "MSG",
            "MSG:",
            "PRGV:1,2,0",
            "TINFO:x,y",
            "TINFO:0,9",
            "\"",
            "SINFO:\\",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
        assert_eq!(parse("PRGV:0,32768,65536"), Some(Line::Progress(50.0)));
        assert_eq!(seconds("junk"), 0);
    }
}
