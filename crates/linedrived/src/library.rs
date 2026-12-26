// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Where finished files go: names Jellyfin understands, and moving files
//! there safely.

use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use linedrive_api::{Assignment, Episode, Job, Media, MediaKind, Title};

use crate::{config::Library, names::Names, process::Cancelled};

/// Whether a folder's name carries this id, as Jellyfin (`[tmdbid-949]`,
/// `[tmdbid=949]`) or Plex (`{tmdb-949}`) writes it. `service` is `tmdb` or
/// `imdb`.
fn has_id(name: &str, service: &str, id: &str) -> bool {
    let name = name.to_lowercase();
    let tags = [
        format!("[{service}id-"),
        format!("[{service}id="),
        format!("{{{service}-"),
    ];
    tags.iter().any(|tag| {
        name.split_once(tag.as_str())
            .and_then(|(_, rest)| rest.split_once([']', '}']))
            .is_some_and(|(found, _)| found == id)
    })
}

/// The library's folder for something, by its id, whatever it's called.
fn existing_folder(root: &Path, media: &Media) -> Option<String> {
    let tmdb = media.tmdb.map(|id| id.to_string());
    let ids: Vec<(&str, &str)> = [("tmdb", tmdb.as_deref()), ("imdb", media.imdb.as_deref())]
        .into_iter()
        .filter_map(|(service, id)| Some((service, id?)))
        .collect();
    if ids.is_empty() {
        return None;
    }
    fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| ids.iter().any(|(service, id)| has_id(n, service, id)))
        // Always the same one, if there are several.
        .min()
}

/// The names of the episodes from `first` to `last`, as far as they're known.
fn episode_names(media: &Media, season: u16, first: u16, last: u16) -> String {
    if media.season != Some(season) {
        return String::new();
    }
    let names: Vec<&str> = media
        .episodes
        .iter()
        .filter(|e| (first..=last).contains(&e.number) && !e.name.is_empty())
        .map(|e| e.name.as_str())
        .collect();
    names.join(" + ")
}

/// Where a title belongs under its library folder, going by the templates
/// alone. `None` if it's skipped or unidentified.
fn relative(names: &Names, media: &Media, title: &Title) -> Option<Vec<String>> {
    let (template, numbers, name) = match &title.assignment {
        Assignment::Skip => return None,
        Assignment::Movie => (&names.movie, None, String::new()),
        Assignment::Episode {
            season,
            number,
            last,
        } => (
            &names.episode,
            Some((season, number, last)),
            episode_names(media, *season, *number, last.unwrap_or(*number)),
        ),
        Assignment::Extra { name } if name.trim().is_empty() => {
            (&names.extra, None, format!("Extra {}", title.index))
        }
        Assignment::Extra { name } => (&names.extra, None, name.clone()),
    };
    template.render(&|field| match field {
        "title" => Some(media.title.clone()),
        "year" => media.year.map(|y| y.to_string()),
        "tmdb" => media.tmdb.map(|id| id.to_string()),
        "imdb" => media.imdb.clone(),
        "season" => numbers.map(|(season, ..)| season.to_string()),
        "episode" => numbers.map(|(_, number, _)| number.to_string()),
        "last" => numbers.and_then(|(.., last)| last.map(|l| l.to_string())),
        "name" => Some(name.clone()),
        _ => None,
    })
}

/// Where a title belongs, or `None` if it's skipped or unidentified. Looks at
/// the library, which may be a slow network mount: if it already has a folder
/// for this id, that one is used.
pub fn destination(
    library: &Library,
    names: &Names,
    media: &Media,
    title: &Title,
) -> Option<PathBuf> {
    let mut parts = relative(names, media, title)?;
    let root = match media.kind {
        MediaKind::Movie => &library.movies,
        MediaKind::Show => &library.shows,
    };
    if parts.len() > 1
        && let Some(existing) = existing_folder(root, media)
    {
        // A movie named after its folder still is.
        let last = parts.len() - 1;
        if parts[last] == parts[0] {
            parts[last].clone_from(&existing);
        }
        parts[0] = existing;
    }
    let file = format!("{}.mkv", parts.pop()?);
    Some(root.join(parts.iter().collect::<PathBuf>()).join(file))
}

/// An example of each kind of name.
pub fn examples(names: &Names) -> Vec<String> {
    let media = |kind, title: &str, year, tmdb| Media {
        kind,
        title: title.into(),
        year: Some(year),
        tmdb: Some(tmdb),
        imdb: None,
        season: Some(1),
        episodes: vec![Episode {
            number: 2,
            name: "The Detail".into(),
            minutes: None,
        }],
    };
    let movie = media(MediaKind::Movie, "Heat", 1995, 949);
    let show = media(MediaKind::Show, "The Wire", 2002, 1438);
    [
        (&movie, Assignment::Movie),
        (
            &show,
            Assignment::Episode {
                season: 1,
                number: 2,
                last: None,
            },
        ),
        (
            &movie,
            Assignment::Extra {
                name: "Making Of".into(),
            },
        ),
    ]
    .into_iter()
    .filter_map(|(media, assignment)| {
        let title = Title {
            assignment,
            ..Title::default()
        };
        let parts = relative(names, media, &title)?;
        Some(format!("{}.mkv", parts.join("/")))
    })
    .collect()
}

/// Checks a job can be filed. Looks at the library, which may be a slow
/// network mount, so don't call it with a lock held.
pub fn check(library: &Library, names: &Names, job: &Job, replace: bool) -> Result<()> {
    let media = job.media.as_ref().context("say what this disc is first")?;
    ensure!(!media.title.trim().is_empty(), "it needs a title");
    ensure!(job.wanted().next().is_some(), "every title is skipped");
    let mut seen: Vec<(PathBuf, u32)> = Vec::new();
    for title in job.wanted() {
        match (&title.assignment, media.kind) {
            (Assignment::Movie, MediaKind::Show) => {
                bail!("title {} is a movie, but this is a show", title.index)
            }
            (Assignment::Episode { .. }, MediaKind::Movie) => {
                bail!("title {} is an episode, but this is a movie", title.index)
            }
            (
                Assignment::Episode {
                    number,
                    last: Some(last),
                    ..
                },
                _,
            ) if last <= number => bail!("title {} ends before it starts", title.index),
            _ => {}
        }
        let to = destination(library, names, media, title).context("that name can't be used")?;
        if let Some((_, other)) = seen.iter().find(|(path, _)| *path == to) {
            bail!(
                "titles {other} and {} would both be {}",
                title.index,
                to.file_name().unwrap_or_default().to_string_lossy()
            );
        }
        ensure!(
            replace || !to.exists(),
            "{} is already in the library",
            to.display()
        );
        seen.push((to, title.index));
    }
    Ok(())
}

/// Copies `from` into the library under a hidden name, then renames it, so
/// Jellyfin never sees half a file. `from` is left alone.
pub fn deliver(
    root: &Path,
    from: &Path,
    to: &Path,
    replace: bool,
    cancelled: &dyn Fn() -> bool,
    mut progress: impl FnMut(f32),
) -> Result<()> {
    // Making it would hide an unmounted share and fill the local disk.
    ensure!(
        root.is_dir(),
        "the library folder {} isn't there (is it mounted?)",
        root.display()
    );
    if !replace && let Ok(there) = fs::metadata(to) {
        // To the byte the same size: it was filed just before a crash that
        // kept that from being recorded. Nothing was there on approval.
        ensure!(
            there.len() == fs::metadata(from)?.len(),
            "{} is already in the library",
            to.display()
        );
        return Ok(());
    }
    let folder = to.parent().context("no folder")?;
    fs::create_dir_all(folder).with_context(|| format!("making {}", folder.display()))?;
    let name = to.file_name().context("no name")?.to_string_lossy();
    let partial = folder.join(format!(".{name}.partial"));
    let result = copy(from, &partial, cancelled, &mut progress)
        .and_then(|()| Ok(fs::rename(&partial, to)?))
        .with_context(|| format!("writing {}", to.display()));
    if result.is_err() {
        _ = fs::remove_file(&partial);
    }
    result
}

fn copy(
    from: &Path,
    to: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &mut impl FnMut(f32),
) -> Result<()> {
    let mut source = File::open(from)?;
    let total = source.metadata()?.len();
    let mut target = File::create(to)?;
    let mut buffer = vec![0; 4 << 20];
    let mut done = 0u64;
    loop {
        if cancelled() {
            return Err(Cancelled.into());
        }
        let n = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        target.write_all(&buffer[..n])?;
        done += n as u64;
        progress(done as f32 / total.max(1) as f32 * 100.0);
    }
    // NFS reports a full disk or lost server here at the latest.
    target.sync_all()?;
    let written = fs::metadata(to)?.len();
    ensure!(
        written == total,
        "only {written} of {total} bytes got there"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guess::tests::title;

    fn library() -> Library {
        Library {
            movies: "/m".into(),
            shows: "/s".into(),
        }
    }

    fn media(kind: MediaKind, name: &str) -> Media {
        Media {
            kind,
            title: name.into(),
            year: Some(1999),
            tmdb: None,
            imdb: None,
            season: Some(1),
            episodes: vec![
                Episode {
                    number: 1,
                    name: "Who? Me: Part 1/2".into(),
                    minutes: None,
                },
                Episode {
                    number: 2,
                    name: "Mr. B".into(),
                    minutes: None,
                },
            ],
        }
    }

    fn path(media: &Media, assignment: Assignment) -> String {
        let t = Title {
            assignment,
            ..title(4, 40.0)
        };
        destination(&library(), &Names::default(), media, &t)
            .unwrap()
            .display()
            .to_string()
    }

    #[test]
    fn names_are_jellyfins() {
        let movie = media(MediaKind::Movie, "Alien: Covenant");
        assert_eq!(
            path(&movie, Assignment::Movie),
            "/m/Alien - Covenant (1999)/Alien - Covenant (1999).mkv"
        );
        assert_eq!(
            path(
                &movie,
                Assignment::Extra {
                    name: "Vol. 1".into()
                }
            ),
            "/m/Alien - Covenant (1999)/extras/Vol. 1.mkv"
        );
        let show = media(MediaKind::Show, "Show");
        let episode = |season, number, last| Assignment::Episode {
            season,
            number,
            last,
        };
        assert_eq!(
            path(&show, episode(1, 1, None)),
            "/s/Show (1999)/Season 01/Show (1999) S01E01 - Who Me - Part 1-2.mkv"
        );
        assert_eq!(
            path(&show, episode(1, 1, Some(2))),
            "/s/Show (1999)/Season 01/Show (1999) S01E01-E02 - Who Me - Part 1-2 + Mr. B.mkv"
        );
        // Another season's episodes aren't named after this one's.
        assert_eq!(
            path(&show, episode(2, 1, None)),
            "/s/Show (1999)/Season 02/Show (1999) S02E01.mkv"
        );
    }

    #[test]
    fn folders_carry_the_tmdb_id() {
        let mut movie = media(MediaKind::Movie, "Heat");
        movie.tmdb = Some(949);
        assert_eq!(
            path(&movie, Assignment::Movie),
            "/m/Heat (1999) [tmdbid-949]/Heat (1999) [tmdbid-949].mkv"
        );
        let mut show = media(MediaKind::Show, "Show");
        show.tmdb = Some(7);
        show.episodes.clear();
        let episode = Assignment::Episode {
            season: 1,
            number: 1,
            last: None,
        };
        assert_eq!(
            path(&show, episode.clone()),
            "/s/Show (1999) [tmdbid-7]/Season 01/Show (1999) S01E01.mkv"
        );

        let imdb = Media {
            tmdb: None,
            imdb: Some("tt0113277".into()),
            ..movie
        };
        assert_eq!(
            path(&imdb, Assignment::Movie),
            "/m/Heat (1999) [imdbid-tt0113277]/Heat (1999) [imdbid-tt0113277].mkv"
        );

        // A folder that's already there for it is used as it is.
        let dir = tempfile::tempdir().unwrap();
        for name in ["Show [tmdbid=77]", "The Show (US) {tmdb-7}"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        let library = Library {
            movies: dir.path().into(),
            shows: dir.path().into(),
        };
        let t = Title {
            assignment: episode,
            ..title(0, 40.0)
        };
        assert_eq!(
            destination(&library, &Names::default(), &show, &t).unwrap(),
            dir.path()
                .join("The Show (US) {tmdb-7}/Season 01/Show (1999) S01E01.mkv")
        );
    }

    #[test]
    fn names_follow_the_templates() {
        let names: Names = toml::from_str(
            "movie = '{title}< ({year})>< {tmdb}>'\n\
             episode = '{title}/{season}x{episode:02}< {name}>'\n",
        )
        .unwrap();
        assert_eq!(
            examples(&names),
            [
                "Heat (1995) 949.mkv",
                "The Wire/1x02 The Detail.mkv",
                "Heat (1995) [tmdbid-949]/extras/Making Of.mkv",
            ]
        );
    }

    #[test]
    fn folders_are_found_by_either_id() {
        assert!(has_id("Heat [imdbid-tt0113277]", "imdb", "tt0113277"));
        assert!(has_id("Heat {imdb-tt0113277}", "imdb", "tt0113277"));
        assert!(!has_id("Heat [imdbid-tt01132778]", "imdb", "tt0113277"));
        assert!(!has_id("Heat [tmdbid-949]", "imdb", "949"));
    }

    #[test]
    fn a_movie_stays_named_after_an_existing_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Heat {tmdb-949}")).unwrap();
        let library = Library {
            movies: dir.path().into(),
            shows: "/s".into(),
        };
        let mut movie = media(MediaKind::Movie, "Heat");
        movie.tmdb = Some(949);
        let t = Title {
            assignment: Assignment::Movie,
            ..title(0, 1.0)
        };
        let to = |names: &Names| {
            let path = destination(&library, names, &movie, &t).unwrap();
            let path = path.strip_prefix(dir.path()).unwrap();
            path.display().to_string()
        };
        assert_eq!(to(&Names::default()), "Heat {tmdb-949}/Heat {tmdb-949}.mkv");
        // With no folder in the template, there's none to match.
        let flat: Names = toml::from_str("movie = '{title}'").unwrap();
        assert_eq!(to(&flat), "Heat.mkv");
    }

    #[test]
    fn delivers_whole_files_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a");
        fs::write(&from, "movie").unwrap();
        let root = dir.path().join("lib");
        let to = root.join("X/X.mkv");
        let go = |replace, stop| deliver(&root, &from, &to, replace, &|| stop, |_| {});
        assert!(
            go(false, false)
                .unwrap_err()
                .to_string()
                .contains("mounted")
        );
        assert!(!root.exists());
        fs::create_dir(&root).unwrap();
        assert!(go(false, true).is_err());
        assert_eq!(fs::read_dir(root.join("X")).unwrap().count(), 0);
        go(false, false).unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "movie");
        // The same file again was filed before a crash; another isn't ours.
        go(false, false).unwrap();
        fs::write(&to, "another movie").unwrap();
        assert!(
            go(false, false)
                .unwrap_err()
                .to_string()
                .contains("already")
        );
        go(true, false).unwrap();
    }
}
