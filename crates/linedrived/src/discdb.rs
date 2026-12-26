// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Known discs: which title is which episode, movie or extra, from
//! TheDiscDb (<https://github.com/TheDiscDb/data>, MIT).
//!
//! `linedrived index` boils its data down to a text file, looked up here
//! without going online. Each disc is a `D` line followed by a `T` line for
//! every title someone has identified:
//!
//! ```text
//! D  show|movie  tmdb  year  title  disc
//! T  source  seconds  bytes  movie|extra|S.E|S.E-L  name
//! ```

use std::{fs, path::Path};

use anyhow::{Context, Result};
use linedrive_api::{Assignment, Episode, Media, MediaKind, Title};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
struct KnownTitle {
    source: String,
    seconds: u32,
    bytes: u64,
    role: Assignment,
    name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KnownDisc {
    kind: MediaKind,
    tmdb: Option<u64>,
    year: Option<u16>,
    title: String,
    disc: String,
    titles: Vec<KnownTitle>,
}

#[derive(Debug, Default)]
pub struct Index {
    discs: Vec<KnownDisc>,
}

fn role_text(role: &Assignment) -> String {
    match role {
        Assignment::Movie => "movie".into(),
        Assignment::Episode {
            season,
            number,
            last: None,
        } => format!("{season}.{number}"),
        Assignment::Episode {
            season,
            number,
            last: Some(last),
        } => format!("{season}.{number}-{last}"),
        Assignment::Extra { .. } | Assignment::Skip => "extra".into(),
    }
}

fn role(text: &str, name: &str) -> Option<Assignment> {
    match text {
        "movie" => Some(Assignment::Movie),
        "extra" => Some(Assignment::Extra { name: name.into() }),
        _ => {
            let (season, numbers) = text.split_once('.')?;
            episode(season, numbers)
        }
    }
}

/// `1`, `2` or `1`, `2-3`.
fn episode(season: &str, numbers: &str) -> Option<Assignment> {
    let (first, last) = match numbers.split_once('-') {
        Some((first, last)) => (first, Some(last.trim().parse().ok()?)),
        None => (numbers, None),
    };
    Some(Assignment::Episode {
        season: season.trim().parse().ok()?,
        number: first.trim().parse().ok()?,
        last,
    })
}

/// What a scanned disc turned out to be.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub media: Media,
    /// The disc's name, e.g. `Season 3, Disc 3`.
    pub disc: String,
}

impl Index {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Ok(Self::parse(&text))
    }

    /// Lines it can't read are left out.
    pub fn parse(text: &str) -> Self {
        let mut discs: Vec<KnownDisc> = Vec::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f[..] {
                ["D", kind, tmdb, year, title, disc] => discs.push(KnownDisc {
                    kind: if kind == "show" {
                        MediaKind::Show
                    } else {
                        MediaKind::Movie
                    },
                    tmdb: tmdb.parse().ok(),
                    year: year.parse().ok(),
                    title: title.into(),
                    disc: disc.into(),
                    titles: vec![],
                }),
                ["T", source, seconds, bytes, what, name] => {
                    if let (Some(disc), Ok(seconds), Ok(bytes), Some(role)) = (
                        discs.last_mut(),
                        seconds.parse(),
                        bytes.parse(),
                        role(what, name),
                    ) {
                        disc.titles.push(KnownTitle {
                            source: source.into(),
                            seconds,
                            bytes,
                            role,
                            name: name.into(),
                        });
                    }
                }
                _ => {}
            }
        }
        Self { discs }
    }

    pub fn len(&self) -> usize {
        self.discs.len()
    }

    /// Finds the disc these titles are from, and fills in what each one is.
    /// Extras get their name but stay skipped. Titles shorter than
    /// `min_seconds` weren't scanned, so they aren't missed.
    pub fn identify(&self, titles: &mut [Title], min_seconds: u32) -> Option<Found> {
        let same = |t: &Title, k: &KnownTitle| {
            t.source == k.source
                && t.seconds.abs_diff(k.seconds) <= 1
                // MakeMKV releases differ a little in how they count.
                && t.bytes.abs_diff(k.bytes) <= k.bytes / 100
        };
        let (disc, _) = self
            .discs
            .iter()
            .filter_map(|disc| {
                let listed: Vec<_> = disc
                    .titles
                    .iter()
                    .filter(|k| k.seconds > min_seconds)
                    .collect();
                let found: Vec<_> = listed
                    .iter()
                    .filter(|k| titles.iter().any(|t| same(t, k)))
                    .collect();
                let main = found
                    .iter()
                    .any(|k| !matches!(k.role, Assignment::Extra { .. }));
                (main && found.len() * 5 >= listed.len() * 4).then_some((disc, found.len()))
            })
            .max_by_key(|(_, found)| *found)?;

        let mut episodes = Vec::new();
        let mut main_season = None;
        for t in titles.iter_mut() {
            t.assignment = Assignment::Skip;
            t.sure = true;
            let Some(known) = disc.titles.iter().find(|k| same(t, k)) else {
                continue;
            };
            t.known_as = Some(known.name.clone());
            match known.role {
                Assignment::Extra { .. } | Assignment::Skip => {}
                Assignment::Movie => t.assignment = Assignment::Movie,
                Assignment::Episode { season, number, .. } => {
                    t.assignment = known.role.clone();
                    if *main_season.get_or_insert(season) == season {
                        episodes.push(Episode {
                            number,
                            name: known.name.clone(),
                            minutes: None,
                        });
                    }
                }
            }
        }
        // The same thing listed twice (say, a second cut) is for a person to
        // choose between, so keep the first.
        let mut seen = Vec::new();
        for t in titles
            .iter_mut()
            .filter(|t| t.assignment != Assignment::Skip)
        {
            if seen.contains(&t.assignment) {
                t.assignment = Assignment::Skip;
            } else {
                seen.push(t.assignment.clone());
            }
        }
        Some(Found {
            media: Media {
                kind: disc.kind,
                title: disc.title.clone(),
                year: disc.year,
                tmdb: disc.tmdb,
                imdb: None,
                season: main_season,
                episodes,
            },
            disc: disc.disc.clone(),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawMetadata {
    title: Option<String>,
    year: Option<u16>,
    external_ids: Option<RawIds>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawIds {
    tmdb: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawDisc {
    name: Option<String>,
    titles: Option<Vec<RawTitle>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawTitle {
    source_file: Option<String>,
    duration: Option<String>,
    size: Option<u64>,
    item: Option<RawItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawItem {
    title: Option<String>,
    r#type: Option<String>,
    season: Option<String>,
    episode: Option<String>,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    // Some files start with a byte order mark.
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn sorted_dirs(path: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut out: Vec<_> = fs::read_dir(path)
        .with_context(|| format!("listing {}", path.display()))?
        .filter_map(|e| Some(e.ok()?.path()))
        .collect();
    out.sort();
    Ok(out)
}

/// Builds the index from a checkout of TheDiscDb's data.
pub fn build(checkout: &Path) -> Result<String> {
    let clean = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::from("# From https://github.com/TheDiscDb/data (MIT).\n");
    for (folder, kind) in [("movie", "movie"), ("series", "show")] {
        for work in sorted_dirs(&checkout.join("data").join(folder))? {
            let Some(meta) = read_json::<RawMetadata>(&work.join("metadata.json")) else {
                continue;
            };
            let tmdb = meta.external_ids.and_then(|i| i.tmdb).unwrap_or_default();
            let year = meta.year.map(|y| y.to_string()).unwrap_or_default();
            let title = clean(&meta.title.unwrap_or_default());
            for release in sorted_dirs(&work)?.into_iter().filter(|p| p.is_dir()) {
                for file in sorted_dirs(&release)? {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    if !(name.starts_with("disc") && name.ends_with(".json")) {
                        continue;
                    }
                    let Some(disc) = read_json::<RawDisc>(&file) else {
                        continue;
                    };
                    let mut lines = String::new();
                    let mut main = false;
                    for t in disc.titles.unwrap_or_default() {
                        let (Some(source), Some(duration), Some(size), Some(item)) =
                            (t.source_file, t.duration, t.size, t.item)
                        else {
                            continue;
                        };
                        let role = match item.r#type.as_deref() {
                            Some("MainMovie") => Assignment::Movie,
                            Some("Episode") => {
                                let Some(e) = item
                                    .season
                                    .zip(item.episode)
                                    .and_then(|(s, e)| episode(&s, &e))
                                else {
                                    continue;
                                };
                                e
                            }
                            _ => Assignment::Extra {
                                name: String::new(),
                            },
                        };
                        main |= !matches!(role, Assignment::Extra { .. });
                        lines += &format!(
                            "T\t{}\t{}\t{size}\t{}\t{}\n",
                            clean(&source),
                            crate::makemkv::seconds(&duration),
                            role_text(&role),
                            clean(&item.title.unwrap_or_default()),
                        );
                    }
                    if main {
                        let disc = clean(&disc.name.unwrap_or_default());
                        out += &format!("D\t{kind}\t{tmdb}\t{year}\t{title}\t{disc}\n{lines}");
                    }
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guess::tests::title;

    const INDEX: &str = "# comment\n\
        D\tshow\t66732\t2016\tStranger Things\tDisc 1\n\
        T\t00000.mpls\t2852\t1000\t1.1\tChapter One\n\
        T\t00001.mpls\t3264\t2000\t1.2-3\tChapter Two\n\
        T\t00002.mpls\t600\t300\textra\tMaking of\n\
        T\t00009.mpls\t30\t3\textra\tToo short to scan\n\
        D\tmovie\t949\t1995\tHeat\tBlu-ray\n\
        T\t00800.mpls\t10214\t5000\tmovie\tHeat\n\
        T\tbad\tline\n";

    fn scanned(index: u32, seconds: u32, bytes: u64) -> Title {
        Title {
            seconds,
            bytes,
            ..title(index, 0.0)
        }
    }

    #[test]
    fn a_listed_disc_is_filled_in() {
        let index = Index::parse(INDEX);
        assert_eq!(index.len(), 2);
        let mut titles = vec![
            scanned(0, 2852, 1000),
            scanned(1, 3264, 2005),
            scanned(2, 600, 300),
            scanned(3, 900, 7),
        ];
        let found = index.identify(&mut titles, 300).unwrap();
        assert_eq!(found.media.title, "Stranger Things");
        assert_eq!(found.media.season, Some(1));
        assert_eq!(found.media.episodes[0].name, "Chapter One");
        assert_eq!(
            titles[1].assignment,
            Assignment::Episode {
                season: 1,
                number: 2,
                last: Some(3)
            }
        );
        assert_eq!(titles[2].assignment, Assignment::Skip);
        assert_eq!(titles[2].known_as.as_deref(), Some("Making of"));
        assert_eq!(titles[3].known_as, None);
    }

    #[test]
    fn another_disc_is_not() {
        let index = Index::parse(INDEX);
        // One title in common isn't enough.
        assert!(index.identify(&mut [scanned(0, 2852, 1000)], 300).is_none());
        // Nor is the right length at another size.
        assert!(
            index
                .identify(&mut [scanned(800, 10214, 9000)], 300)
                .is_none()
        );
        assert!(index.identify(&mut [], 300).is_none());
    }

    #[test]
    fn builds_from_a_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("data/series/Show (2001)");
        let release = work.join("2010-dvd");
        fs::create_dir_all(&release).unwrap();
        fs::create_dir_all(dir.path().join("data/movie")).unwrap();
        fs::write(
            work.join("metadata.json"),
            "\u{feff}{\"Title\":\"Show\",\"Year\":2001,\"ExternalIds\":{\"Tmdb\":\"5\"}}",
        )
        .unwrap();
        fs::write(
            release.join("disc01.json"),
            r#"{"Name":"Disc 1","Titles":[
                {"SourceFile":"01","Duration":"0:43:10","Size":9,
                 "Item":{"Title":"The\tPilot","Type":"Episode","Season":"1","Episode":"1-2"}},
                {"SourceFile":"02","Duration":"0:01:00","Size":1}]}"#,
        )
        .unwrap();
        assert!(
            build(dir.path())
                .unwrap()
                .ends_with("D\tshow\t5\t2001\tShow\tDisc 1\nT\t01\t2590\t9\t1.1-2\tThe Pilot\n")
        );
    }
}
