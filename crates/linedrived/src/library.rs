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
use linedrive_api::{Assignment, Job, Media, MediaKind, Title};

use crate::{config::Library, process::Cancelled};

/// Makes a name safe as one path component, on Windows clients too.
fn component(name: &str) -> String {
    let cleaned: String = name
        .replace(": ", " - ")
        .chars()
        .map(|c| match c {
            '/' | '\\' | '|' => '-',
            ':' | '*' | '?' | '"' | '<' | '>' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let mut cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    // Most filesystems take 255 bytes; leave room for the rest of the name.
    while cleaned.len() > 120 {
        cleaned.pop();
    }
    cleaned.trim_matches([' ', '.']).to_owned()
}

fn episode_name(media: &Media, season: u16, first: u16, last: Option<u16>) -> String {
    let mut name = format!("{} S{season:02}E{first:02}", component(&media.full_name()));
    if let Some(last) = last {
        name += &format!("-E{last:02}");
    }
    if media.season == Some(season) {
        let titles: Vec<String> = media
            .episodes
            .iter()
            .filter(|e| (first..=last.unwrap_or(first)).contains(&e.number))
            .map(|e| component(&e.name))
            .filter(|n| !n.is_empty())
            .collect();
        if !titles.is_empty() {
            name += &format!(" - {}", titles.join(" + "));
        }
    }
    name
}

/// Whether a folder's name carries this TMDb id, as Jellyfin
/// (`[tmdbid-949]`, `[tmdbid=949]`) or Plex (`{tmdb-949}`) writes it.
fn has_id(name: &str, id: u64) -> bool {
    let name = name.to_lowercase();
    ["[tmdbid-", "[tmdbid=", "{tmdb-"].iter().any(|tag| {
        name.split_once(tag)
            .and_then(|(_, rest)| rest.split_once([']', '}']))
            .is_some_and(|(found, _)| found == id.to_string())
    })
}

/// The movie's or show's folder: the one the library already has for its
/// TMDb id, whatever it's called, or else `Title (Year) [tmdbid-949]`, which
/// tells Jellyfin exactly what it is.
fn folder(root: &Path, media: &Media) -> Option<String> {
    let name = component(&media.full_name());
    if name.is_empty() {
        return None;
    }
    let Some(id) = media.tmdb else {
        return Some(name);
    };
    let existing = fs::read_dir(root).ok().and_then(|entries| {
        entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| has_id(n, id))
            // Always the same one, if there are several.
            .min()
    });
    Some(existing.unwrap_or_else(|| format!("{name} [tmdbid-{id}]")))
}

/// Where a title belongs, or `None` if it's skipped or unidentified. Looks at
/// the library, which may be a slow network mount.
pub fn destination(library: &Library, media: &Media, title: &Title) -> Option<PathBuf> {
    let root = match media.kind {
        MediaKind::Movie => &library.movies,
        MediaKind::Show => &library.shows,
    };
    let folder = folder(root, media)?;
    let root = root.join(&folder);
    // Appended rather than set: names may hold dots.
    let file = |name: String| format!("{name}.mkv");
    match &title.assignment {
        Assignment::Skip => None,
        Assignment::Movie => Some(root.join(file(folder))),
        Assignment::Episode {
            season,
            number,
            last,
        } => Some(
            root.join(format!("Season {season:02}"))
                .join(file(episode_name(media, *season, *number, *last))),
        ),
        Assignment::Extra { name } => {
            let mut name = component(name);
            if name.is_empty() {
                name = format!("Extra {}", title.index);
            }
            Some(root.join("extras").join(file(name)))
        }
    }
}

/// Checks a job can be filed. Looks at the library, which may be a slow
/// network mount, so don't call it with a lock held.
pub fn check(library: &Library, job: &Job, replace: bool) -> Result<()> {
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
        let to = destination(library, media, title).context("that name can't be used")?;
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
    ensure!(
        replace || !to.exists(),
        "{} is already in the library",
        to.display()
    );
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
    use linedrive_api::Episode;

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
        destination(&library(), media, &t)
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
            destination(&library, &show, &t).unwrap(),
            dir.path()
                .join("The Show (US) {tmdb-7}/Season 01/Show (1999) S01E01.mkv")
        );
    }

    #[test]
    fn names_cannot_leave_the_library() {
        let mut evil = media(MediaKind::Movie, "../../etc");
        assert_eq!(
            path(&evil, Assignment::Movie),
            "/m/-..-etc (1999)/-..-etc (1999).mkv"
        );
        evil.title = "..".into();
        evil.year = None;
        let t = Title {
            assignment: Assignment::Movie,
            ..title(0, 1.0)
        };
        assert_eq!(destination(&library(), &evil, &t), None);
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
        assert!(
            go(false, false)
                .unwrap_err()
                .to_string()
                .contains("already")
        );
        go(true, false).unwrap();
    }
}
