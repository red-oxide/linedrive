// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Guesses: what a disc's label says, which title is the movie, and which
//! episodes its titles are. Everything here only fills in the review.

use linedrive_api::{Assignment, Episode, Media, MediaKind, Title};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    pub season: Option<u16>,
    pub disc: Option<u16>,
}

/// Words on labels that aren't part of the name.
const NOISE: &[&str] = &[
    "BD",
    "BLURAY",
    "BLU",
    "RAY",
    "DVD",
    "UHD",
    "4K",
    "WS",
    "FS",
    "WIDESCREEN",
    "FULLSCREEN",
    "16X9",
    "4X3",
    "NTSC",
    "PAL",
    "VIDEO",
    "LOGICAL",
    "VOLUME",
    "ID",
    "CDROM",
    "UNTITLED",
    "BLANK",
];

/// Reads names like `THE_WIRE_S1_D2` or `Planet Earth: Season 1 Disc 3`.
pub fn label(text: &str) -> Label {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || "_.-:,()[]".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Label::default();
    let mut name = Vec::new();
    // Once a season or disc number turns up, the name is over.
    let mut ended = false;
    let mut i = 0;
    while i < words.len() {
        let upper = words[i].to_uppercase();
        let next = words.get(i + 1).and_then(|w| w.parse::<u16>().ok());
        i += 1;
        match (upper.as_str(), next) {
            ("SEASON" | "SERIES", Some(n)) => {
                out.season = Some(n);
                (ended, i) = (true, i + 1);
                continue;
            }
            ("DISC" | "DISK" | "D", Some(n)) => {
                out.disc = Some(n);
                (ended, i) = (true, i + 1);
                continue;
            }
            _ => {}
        }
        if let Some((season, disc)) = marker(&upper) {
            out.season = season.or(out.season);
            out.disc = disc.or(out.disc);
            ended = true;
        } else if !ended && !NOISE.contains(&upper.as_str()) {
            name.push(words[i - 1]);
        }
    }
    let name = name.join(" ");
    out.name = if name.chars().any(char::is_lowercase) {
        name
    } else {
        title_case(&name)
    };
    out
}

/// Reads one word such as `S1`, `S01D2`, `D3`, `SEASON2` or `DISC1`.
fn marker(word: &str) -> Option<(Option<u16>, Option<u16>)> {
    let number = |text: &str, prefixes: &[&str]| {
        prefixes.iter().find_map(|p| {
            let rest = text.strip_prefix(p)?;
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            // Four digits are a year or part of the name.
            (1..=2)
                .contains(&digits)
                .then(|| (rest[..digits].parse().ok(), rest[digits..].to_owned()))
        })
    };
    let disc = |text: &str| match number(text, &["DISC", "DISK", "D"]) {
        Some((n, rest)) if rest.is_empty() => n,
        _ => None,
    };
    if let Some((season, rest)) = number(word, &["SEASON", "SERIES", "S"]) {
        if rest.is_empty() {
            return Some((season, None));
        }
        return disc(&rest).map(|d| (season, Some(d)));
    }
    disc(word).map(|d| (None, Some(d)))
}

fn title_case(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// For comparing names: lowercase letters and digits only.
pub fn normalize(name: &str) -> String {
    name.replace('&', "and")
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn median(mut values: Vec<u32>) -> Option<u32> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

/// A show if the label gives a season, or at least three titles run about as
/// long as each other; else a movie.
pub fn kind(label: &Label, titles: &[Title]) -> MediaKind {
    if label.season.is_some() {
        return MediaKind::Show;
    }
    let lengths: Vec<u32> = unique(titles)
        .iter()
        .map(|t| t.seconds)
        .filter(|s| (15 * 60..75 * 60).contains(s))
        .collect();
    let alike = median(lengths.clone()).map_or(0, |m| {
        lengths.iter().filter(|s| s.abs_diff(m) < m / 5).count()
    });
    if alike >= 3 {
        MediaKind::Show
    } else {
        MediaKind::Movie
    }
}

/// Whether it's a Blu-ray title: a playlist (`00100.mpls`, or `00100.mpls(1)`
/// for part of one) or a bare stream (`00100.m2ts`).
fn is_bluray(title: &Title) -> bool {
    is_playlist(title) || title.source.contains(".m2ts")
}

fn is_playlist(title: &Title) -> bool {
    title.source.contains(".mpls")
}

/// Blu-ray segments are files, so titles can be compared by them. A DVD
/// numbers each title's segments from 1.
fn segments(title: &Title) -> Vec<u32> {
    if !is_bluray(title) {
        return vec![];
    }
    title
        .segments
        .split(',')
        .filter_map(|part| {
            let (first, last) = part.split_once('-').unwrap_or((part, part));
            let first: u32 = first.trim().parse().ok()?;
            let last: u32 = last.trim().parse().ok()?;
            // A nonsense range shouldn't fill the memory.
            (last.saturating_sub(first) < 1000).then_some(first..=last)
        })
        .flatten()
        .collect()
}

/// The titles, less copies of an earlier one.
fn unique(titles: &[Title]) -> Vec<&Title> {
    let mut out: Vec<&Title> = Vec::new();
    for t in titles {
        let duplicate = out.iter().any(|o| {
            o.seconds == t.seconds
                && (o.bytes == t.bytes || {
                    let ours = segments(t);
                    !ours.is_empty() && ours == segments(o)
                })
        });
        if !duplicate {
            out.push(t);
        }
    }
    out
}

/// The title that's most likely the movie, and the others about as long.
/// Some Blu-rays carry many scrambled copies of the movie to foil this.
pub fn main_title(titles: &[Title]) -> Option<(u32, Vec<u32>)> {
    let titles = unique(titles);
    let longest = titles.iter().map(|t| t.seconds).max()?;
    let mut near: Vec<&Title> = titles
        .into_iter()
        .filter(|t| longest - t.seconds <= longest / 50)
        .collect();
    near.sort_by_key(|t| (std::cmp::Reverse(t.chapters), t.index));
    let main = near.remove(0).index;
    Some((main, near.iter().map(|t| t.index).collect()))
}

/// What matching titles to episodes came to.
#[derive(Debug, PartialEq, Eq)]
pub struct Match {
    pub title: u32,
    pub number: u16,
    pub last: Option<u16>,
    pub sure: bool,
}

/// How many minutes off TMDb's runtime an episode may be and still count as
/// a sure match. TMDb rounds, and often counts the broadcast's length.
const CLOSE: f32 = 2.5;
/// How many minutes worse every other episode has to fit for a sure match.
const CLEAR: f32 = 1.0;

/// Matches titles to a run of episodes.
///
/// `first` is the episode the disc starts with, if known; without it, every
/// start is tried. Discs don't agree on how they order episodes, so a few
/// orders are tried too, and the one whose runtimes fit best wins. A match is
/// only `sure` when the runtime rules out the season's other episodes: most
/// discs are in playlist order, but far from all.
pub fn episodes(all: &[Title], season: &[Episode], first: Option<u16>) -> Vec<Match> {
    let mut titles = episode_titles(all, season);
    titles.sort_by_key(|t| (source_number(t), t.index));
    let by_source = play_all_order(all, &titles).unwrap_or_else(|| titles.clone());
    let count_from = |number: u16| {
        by_source
            .iter()
            .zip(number..)
            .map(|(t, number)| Match {
                title: t.index,
                number,
                last: None,
                sure: false,
            })
            .collect()
    };
    if titles.is_empty() {
        return vec![];
    }
    if season.is_empty() {
        return count_from(first.unwrap_or(1));
    }
    let known = first.and_then(|f| season.iter().position(|e| e.number == f));
    let starts = known.map_or(0..season.len(), |k| k..k + 1);

    let mut orders = vec![by_source.clone()];
    if play_all_order(all, &titles).is_none() {
        titles.sort_by_key(|t| (segments(t), source_number(t)));
        orders.push(titles.clone());
        titles.sort_by_key(|t| t.index);
        orders.push(titles);
    }

    let mut best: Option<(f32, usize, &Vec<&Title>, Vec<usize>)> = None;
    for order in &orders {
        for start in starts.clone() {
            if let Some((cost, plan)) = align(order, &season[start..])
                // Another order has to fit better by more than rounding.
                && best.as_ref().is_none_or(|b| cost + 1.0 < b.0)
            {
                best = Some((cost, start, order, plan));
            }
        }
    }
    let Some((_, start, order, plan)) = best else {
        // More titles than episodes left: number them on, for the reviewer.
        return count_from(first.unwrap_or(season[0].number));
    };
    let mut at = start;
    let mut out: Vec<Match> = order
        .iter()
        .zip(plan)
        .map(|(t, count)| {
            let run = &season[at..at + count];
            at += count;
            let off = misfit(t, run);
            let rival = season
                .iter()
                .filter(|e| run.iter().all(|r| r.number != e.number))
                .map(|e| misfit(t, std::slice::from_ref(e)))
                .fold(f32::INFINITY, f32::min);
            Match {
                title: t.index,
                number: run[0].number,
                last: (count > 1).then(|| run[count - 1].number),
                // Twice the length is as often a "play all" as a two-parter.
                sure: count == 1 && off <= CLOSE && off + CLEAR < rival,
            }
        })
        .collect();
    out.sort_by_key(|m| (m.number, m.title));
    out
}

/// The order a "play all" title plays `titles` in, if the disc has one that
/// plays every one of them. It says outright how the episodes go.
fn play_all_order<'a>(all: &[Title], titles: &[&'a Title]) -> Option<Vec<&'a Title>> {
    if titles.len() < 2 {
        return None;
    }
    all.iter().find_map(|t| {
        let plays = segments(t);
        let mut order = titles
            .iter()
            .map(|t| {
                let ours = segments(t);
                // Each episode starts somewhere in it.
                let at = plays.iter().position(|s| {
                    ours.contains(s)
                        && titles.iter().filter(|o| segments(o).contains(s)).count() == 1
                })?;
                Some((at, *t))
            })
            .collect::<Option<Vec<_>>>()?;
        order.sort_by_key(|(at, _)| *at);
        Some(order.into_iter().map(|(_, t)| t).collect())
    })
}

/// `00801.mpls` is 801.
fn source_number(title: &Title) -> u32 {
    let digits: String = title
        .source
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap_or(u32::MAX)
}

/// The titles that look like episodes: no copies, no "play all", nothing far
/// shorter than the rest, and one cut of each.
fn episode_titles<'a>(titles: &'a [Title], season: &[Episode]) -> Vec<&'a Title> {
    let mut titles = unique(titles);
    // "Play all" runs as long as all the titles it plays put together.
    let total: u32 = titles.iter().map(|t| t.seconds).sum();
    if titles.len() > 2
        && let Some(longest) = titles.iter().map(|t| t.seconds).max()
        && let rest = total - longest
        && titles
            .iter()
            .filter(|t| t.seconds < longest)
            .all(|t| t.seconds < longest * 2 / 3)
        && longest.abs_diff(rest) < longest / 5
    {
        titles.retain(|t| t.seconds < longest);
    }
    let known = median(
        season
            .iter()
            .filter_map(|e| e.minutes.map(|m| u32::from(m) * 60))
            .collect(),
    );
    let typical = known.or_else(|| {
        median(
            titles
                .iter()
                .map(|t| t.seconds)
                .filter(|&s| s >= 8 * 60)
                .collect(),
        )
    });
    if let Some(typical) = typical {
        titles.retain(|t| t.seconds * 10 >= typical * 6 && t.seconds * 10 <= typical * 26);
    }

    // A bare stream is part of some playlist.
    if titles.iter().any(|t| is_playlist(t)) {
        titles.retain(|t| is_playlist(t));
    }
    // On Blu-rays: a title made of two or more others is a "play all", and
    // titles that share an episode's video are cuts of it. Keep the shortest.
    let parts: Vec<(u32, Vec<u32>)> = titles.iter().map(|t| (t.index, segments(t))).collect();
    let mut uses: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    for (_, segments) in &parts {
        for s in segments {
            *uses.entry(*s).or_default() += 1;
        }
    }
    // What most titles play is a logo or the credits.
    let shared = |a: &[u32], b: &[u32]| {
        a.iter()
            .any(|s| b.contains(s) && (uses[s] <= 2 || uses[s] * 2 <= parts.len()))
    };
    let of = |t: &Title| &parts.iter().find(|(i, _)| *i == t.index).expect("listed").1;
    let mut by_length = titles.clone();
    by_length.sort_by_key(|t| (t.seconds, t.index));
    let mut kept: Vec<&Title> = Vec::new();
    for t in by_length {
        if !kept.iter().any(|k| shared(of(k), of(t))) {
            kept.push(t);
        }
    }
    kept
}

/// Minutes between a title's length and its episodes' runtimes.
fn misfit(title: &Title, run: &[Episode]) -> f32 {
    match run.iter().map(|e| e.minutes).sum::<Option<u16>>() {
        Some(minutes) => (title.seconds as f32 / 60.0 - f32::from(minutes)).abs(),
        None => CLOSE + 1.0,
    }
}

/// Gives each title one or two episodes, in order, for the least misfit.
/// Returns that and how many episodes each title got; `None` if there are
/// more titles than episodes.
fn align(titles: &[&Title], season: &[Episode]) -> Option<(f32, Vec<usize>)> {
    let (n, m) = (titles.len(), season.len());
    // best[i][j]: titles i.. against episodes j.., and what title i takes.
    let mut best = vec![vec![(f32::INFINITY, 0usize); m + 1]; n + 1];
    best[n].fill((0.0, 0));
    for i in (0..n).rev() {
        for j in 0..m {
            for count in 1..=2.min(m - j) {
                // A small charge, so two-parters have to earn it.
                let extra = if count == 2 { 1.0 } else { 0.0 };
                let cost =
                    misfit(titles[i], &season[j..j + count]) + extra + best[i + 1][j + count].0;
                if cost < best[i][j].0 {
                    best[i][j] = (cost, count);
                }
            }
        }
    }
    if m == 0 || !best[0][0].0.is_finite() {
        return None;
    }
    let mut at = 0;
    let plan = (0..n)
        .map(|i| {
            let count = best[i][at].1;
            at += count;
            count
        })
        .collect();
    Some((best[0][0].0, plan))
}

/// Fills in every title's assignment for `media`, and returns notes for the
/// reviewer.
pub fn assign(titles: &mut [Title], media: &Media, first: Option<u16>) -> Vec<String> {
    let mut notes = Vec::new();
    for t in titles.iter_mut() {
        t.assignment = Assignment::Skip;
        t.sure = true;
    }
    match media.kind {
        MediaKind::Movie => {
            let Some((main, rivals)) = main_title(titles) else {
                return notes;
            };
            if !rivals.is_empty() {
                let list: Vec<String> = rivals.iter().map(u32::to_string).collect();
                notes.push(format!(
                    "Titles {} are about as long as title {main}. Check which is the movie.",
                    list.join(", ")
                ));
            }
            for t in titles.iter_mut().filter(|t| t.index == main) {
                t.assignment = Assignment::Movie;
                t.sure = rivals.is_empty();
            }
        }
        MediaKind::Show => {
            let season = media.season.unwrap_or(1);
            let matches = episodes(titles, &media.episodes, first);
            for m in &matches {
                for t in titles.iter_mut().filter(|t| t.index == m.title) {
                    t.assignment = Assignment::Episode {
                        season,
                        number: m.number,
                        last: m.last,
                    };
                    t.sure = m.sure;
                }
            }
            if matches.iter().any(|m| !m.sure) {
                notes.push("Some episode numbers are guesses (marked ?). Check them.".to_owned());
            }
        }
    }
    notes
}

#[cfg(test)]
pub mod tests {
    use linedrive_api::TitleState;

    use super::*;

    pub fn title(index: u32, minutes: f32) -> Title {
        Title {
            index,
            source: format!("{index:05}.mpls"),
            seconds: (minutes * 60.0) as u32,
            bytes: u64::from(index) + 1,
            chapters: 5,
            resolution: "1920x1080".into(),
            audio: vec![],
            subtitles: 0,
            segments: format!("{index}"),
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
    }

    fn titles(minutes: &[f32]) -> Vec<Title> {
        minutes.iter().zip(0..).map(|(&m, i)| title(i, m)).collect()
    }

    fn season(minutes: &[u16]) -> Vec<Episode> {
        minutes
            .iter()
            .zip(1..)
            .map(|(&m, number)| Episode {
                number,
                name: format!("Episode {number}"),
                minutes: (m > 0).then_some(m),
            })
            .collect()
    }

    fn numbers(matches: &[Match]) -> Vec<(u32, u16)> {
        matches.iter().map(|m| (m.title, m.number)).collect()
    }

    #[test]
    fn labels() {
        for (text, name, season, disc) in [
            ("THE_WIRE_S1_D2", "The Wire", Some(1), Some(2)),
            ("FRIENDS_S03D04", "Friends", Some(3), Some(4)),
            (
                "Planet Earth: Season 1 Disc 3",
                "Planet Earth",
                Some(1),
                Some(3),
            ),
            ("BAND_OF_BROTHERS_DISC1", "Band Of Brothers", None, Some(1)),
            ("DISTRICT_9", "District 9", None, None),
            ("SE7EN", "Se7en", None, None),
            ("BLADE_RUNNER_2049", "Blade Runner 2049", None, None),
            ("DVD_VIDEO", "", None, None),
            ("", "", None, None),
            ("SÉASON_É1", "Séason É1", None, None),
        ] {
            let expected = Label {
                name: name.into(),
                season,
                disc,
            };
            assert_eq!(label(text), expected, "{text}");
        }
    }

    #[test]
    fn a_disc_of_like_titles_is_a_show() {
        let none = Label::default();
        assert_eq!(
            kind(&none, &titles(&[42.0, 43.0, 41.5, 5.0])),
            MediaKind::Show
        );
        assert_eq!(kind(&none, &titles(&[120.0, 20.0, 8.0])), MediaKind::Movie);
    }

    #[test]
    fn the_movie_is_the_longest_and_lookalikes_are_flagged() {
        assert_eq!(main_title(&titles(&[12.0, 131.0, 6.0])), Some((1, vec![])));
        let mut many = titles(&[130.0, 131.0, 131.0]);
        many[2].chapters = 20;
        assert_eq!(main_title(&many), Some((2, vec![0, 1])));
        assert_eq!(main_title(&[]), None);
    }

    #[test]
    fn a_known_start_numbers_on_from_it() {
        let matches = episodes(
            &titles(&[42.0, 44.0, 42.5]),
            &season(&[42, 42, 42, 42, 44, 42, 42]),
            Some(4),
        );
        assert_eq!(numbers(&matches), [(0, 4), (1, 5), (2, 6)]);
        // Only episode 5's length sets it apart.
        assert_eq!(
            matches.iter().map(|m| m.sure).collect::<Vec<_>>(),
            [false, true, false]
        );
    }

    #[test]
    fn distinctive_runtimes_find_the_start() {
        let season = season(&[62, 48, 53, 57, 44, 60, 51, 58]);
        let matches = episodes(&titles(&[57.2, 44.1, 59.8]), &season, None);
        assert_eq!(numbers(&matches), [(0, 4), (1, 5), (2, 6)]);
        assert!(matches[1].sure);
    }

    #[test]
    fn equal_runtimes_are_only_a_guess() {
        let matches = episodes(&titles(&[22.0, 22.0]), &season(&[22; 10]), None);
        assert_eq!(numbers(&matches), [(0, 1), (1, 2)]);
        assert!(matches.iter().all(|m| !m.sure));
    }

    #[test]
    fn a_long_title_is_two_episodes() {
        let matches = episodes(&titles(&[85.0, 42.0]), &season(&[42, 43, 42, 42]), Some(1));
        assert_eq!((matches[0].number, matches[0].last), (1, Some(2)));
        assert_eq!((matches[1].number, matches[1].last), (3, None));
        assert!(!matches[0].sure);
    }

    /// Titles as (source, minutes, segments).
    fn bluray(titles: &[(&str, f32, &str)]) -> Vec<Title> {
        titles
            .iter()
            .zip(0..)
            .map(|(&(source, minutes, segments), i)| Title {
                source: source.into(),
                segments: segments.into(),
                ..title(i, minutes)
            })
            .collect()
    }

    // South Park, seasons 11-15, disc 2.
    #[test]
    fn a_play_all_gives_the_order() {
        let disc = bluray(&[
            ("00007.mpls", 22.0, "23"),
            ("00000.mpls", 22.0, "22"),
            ("00002.mpls", 156.0, "19,20,21,22,23,7,11"),
            ("00006.mpls", 22.0, "21"),
            ("00010.mpls", 22.0, "11"),
            ("00005.mpls", 22.0, "20"),
            ("00009.mpls", 22.0, "7"),
            ("00004.mpls", 22.0, "19"),
        ]);
        let expected = [(7, 8), (5, 9), (3, 10), (1, 11), (0, 12), (6, 13), (4, 14)];
        assert_eq!(
            numbers(&episodes(&disc, &season(&[22; 14]), Some(8))),
            expected
        );
        assert_eq!(numbers(&episodes(&disc, &[], Some(8))), expected);
    }

    // Stranger Things in 4K, disc 5: playlists out of title order, the bare
    // streams behind them, and a logo every title plays.
    #[test]
    fn playlists_win_over_their_streams() {
        let disc = bluray(&[
            ("00006.mpls", 49.0, "12,2,14"),
            ("00004.mpls", 47.0, "12,0,14"),
            ("00005.mpls", 54.0, "12,1,14"),
            ("00003.mpls", 152.0, "12,0,14,12,1,14,12,2,14"),
            ("00002.m2ts", 49.0, "2"),
            ("00001.m2ts", 54.0, "1"),
            ("00000.m2ts", 46.0, "0"),
        ]);
        let matches = episodes(&disc, &season(&[48, 54, 49, 50]), Some(1));
        assert_eq!(numbers(&matches), [(1, 1), (2, 2), (0, 3)]);
    }

    // Black Sails, disc 2: each episode with and without a recap.
    #[test]
    fn one_cut_of_each_episode() {
        let disc = bluray(&[
            ("00100.mpls", 57.0, "1"),
            ("00101.mpls", 54.0, "2"),
            ("00120.mpls", 58.0, "8,1"),
            ("00121.mpls", 55.0, "6,2"),
        ]);
        let matches = episodes(&disc, &season(&[57, 54]), Some(1));
        assert_eq!(numbers(&matches), [(0, 1), (1, 2)]);
    }

    #[test]
    fn odd_segment_maps_are_harmless() {
        let disc = bluray(&[("1.mpls", 42.0, "0-4294967295,x,,-,9-2")]);
        assert_eq!(segments(&disc[0]), Vec::<u32>::new());
    }

    #[test]
    fn play_all_duplicates_and_extras_are_left_out() {
        let mut disc = titles(&[127.0, 42.0, 43.0, 42.0, 6.0, 42.0]);
        disc[5].segments = disc[3].segments.clone();
        let matches = episodes(&disc, &season(&[42, 43, 42, 42]), Some(1));
        assert_eq!(numbers(&matches), [(1, 1), (2, 2), (3, 3)]);
    }

    #[test]
    fn without_a_season_or_with_too_many_titles_it_still_counts() {
        let matches = episodes(&titles(&[42.0, 42.0]), &[], Some(3));
        assert_eq!(numbers(&matches), [(0, 3), (1, 4)]);
        let matches = episodes(&titles(&[42.0, 42.0, 42.0]), &season(&[42, 42]), Some(2));
        assert_eq!(numbers(&matches), [(0, 2), (1, 3), (2, 4)]);
        assert!(matches.iter().all(|m| !m.sure));
        assert!(episodes(&[], &season(&[42]), None).is_empty());
    }
}
