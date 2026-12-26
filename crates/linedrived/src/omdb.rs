// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Looks names up on OMDb, which goes by IMDb ids. It has episode names but
//! not how long each one runs.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use linedrive_api::{Candidate, Episode, MediaKind};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::config;

pub struct Omdb {
    agent: ureq::Agent,
    url: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Results {
    search: Vec<Found>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Found {
    title: String,
    /// `1995`, or `1991–1999` for a show.
    year: Option<String>,
    #[serde(rename = "imdbID")]
    imdb: String,
    #[serde(rename = "Type")]
    kind: Option<String>,
    plot: Option<String>,
    /// `170 min`
    runtime: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Season {
    episodes: Vec<SeasonEpisode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SeasonEpisode {
    title: Option<String>,
    episode: String,
}

fn type_name(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "movie",
        MediaKind::Show => "series",
    }
}

/// OMDb writes `N/A` for what it doesn't know.
fn known(text: Option<String>) -> Option<String> {
    text.filter(|t| t != "N/A" && !t.is_empty())
}

impl Found {
    fn into_candidate(self, kind: MediaKind) -> Candidate {
        Candidate {
            kind,
            tmdb: None,
            imdb: Some(self.imdb),
            title: self.title,
            year: self
                .year
                .and_then(|y| y.get(..4).and_then(|y| y.parse().ok())),
            overview: known(self.plot).unwrap_or_default(),
        }
    }
}

impl Omdb {
    pub fn new(config: &config::Omdb, key: &Path) -> Result<Self> {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        Ok(Self {
            agent,
            url: config.url.clone(),
            key: config::read_secret(key)?,
        })
    }

    /// `None` if there's no such thing. OMDb says so in an answer that's
    /// otherwise a success.
    fn get<T: DeserializeOwned>(&self, query: &[(&str, &str)]) -> Result<Option<T>> {
        let mut request = self.agent.get(&self.url).query("apikey", &self.key);
        for (name, value) in query {
            request = request.query(name, value);
        }
        let answer: Value = match request.call() {
            Ok(mut response) => response
                .body_mut()
                .read_json()
                .context("OMDb sent an answer I can't read")?,
            Err(ureq::Error::StatusCode(401)) => {
                bail!("OMDb refused the key, or its requests for today are used up")
            }
            // The error can quote the address, which holds the key.
            Err(e) => bail!("OMDb: {}", e.to_string().replace(&self.key, "…")),
        };
        if answer["Response"] == "False" {
            let error = answer["Error"].as_str().unwrap_or("it didn't say why");
            // "Movie not found!", "Too many results.", "Incorrect IMDb ID."
            if error.contains("not found") || error.contains("Too many") {
                return Ok(None);
            }
            bail!("OMDb: {error}");
        }
        serde_json::from_value(answer)
            .map(Some)
            .context("OMDb sent an answer I can't read")
    }

    pub fn search(
        &self,
        kind: MediaKind,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<Candidate>> {
        let year = year.map(|y| y.to_string());
        let mut shared = vec![("type", type_name(kind))];
        if let Some(year) = &year {
            shared.push(("y", year));
        }
        let with = |name, value| {
            let mut query = shared.clone();
            query.push((name, value));
            query
        };
        if let Some(found) = self.get::<Results>(&with("s", query))? {
            return Ok(found
                .search
                .into_iter()
                .map(|f| f.into_candidate(kind))
                .collect());
        }
        // Names as short as "Up" have too many results to search. Asking for
        // the title itself still works.
        let exact = self.get::<Found>(&with("t", query))?;
        Ok(exact.map(|f| f.into_candidate(kind)).into_iter().collect())
    }

    fn details(&self, id: &str) -> Result<Found> {
        self.get(&[("i", id)])?
            .with_context(|| format!("OMDb has nothing with the id {id}"))
    }

    pub fn by_id(&self, kind: MediaKind, id: &str) -> Result<Candidate> {
        let found = self.details(id)?;
        if found.kind.as_deref().is_some_and(|k| k != type_name(kind)) {
            bail!("{} isn't a {}", found.title, type_name(kind));
        }
        Ok(found.into_candidate(kind))
    }

    pub fn runtime(&self, id: &str) -> Result<Option<u32>> {
        let runtime = known(self.details(id)?.runtime);
        Ok(runtime.and_then(|r| r.split(' ').next()?.parse().ok()))
    }

    pub fn season(&self, id: &str, season: u16) -> Result<Vec<Episode>> {
        let found: Option<Season> = self.get(&[("i", id), ("Season", &season.to_string())])?;
        let mut episodes: Vec<Episode> = found
            .map_or_else(Vec::new, |s| s.episodes)
            .into_iter()
            .filter_map(|e| {
                Some(Episode {
                    number: e.episode.parse().ok()?,
                    name: known(e.title).unwrap_or_default(),
                    minutes: None,
                })
            })
            .collect();
        episodes.sort_by_key(|e| e.number);
        episodes.dedup_by_key(|e| e.number);
        Ok(episodes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitles::tests::server;

    fn omdb(replies: &[&str]) -> (Omdb, std::sync::mpsc::Receiver<String>) {
        let replies = replies.iter().map(|r| (200, (*r).to_owned())).collect();
        let (url, requests) = server(replies);
        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), "k3y\n").unwrap();
        (
            Omdb::new(
                &config::Omdb {
                    key_file: None,
                    url,
                },
                key.path(),
            )
            .unwrap(),
            requests,
        )
    }

    #[test]
    fn finds_shows_and_their_episodes() {
        let (omdb, requests) = omdb(&[
            r#"{"Search":[{"Title":"Home Improvement","Year":"1991–1999",
                "imdbID":"tt0101120","Type":"series","Poster":"N/A"}],
                "totalResults":"1","Response":"True"}"#,
            r#"{"Title":"Home Improvement","Season":"1","totalSeasons":"8","Episodes":[
                {"Title":"Second","Episode":"2","imdbID":"tt2"},
                {"Title":"Pilot","Released":"1991-09-17","Episode":"1","imdbID":"tt1"},
                {"Title":"N/A","Episode":"3","imdbID":"tt3"}],"Response":"True"}"#,
        ]);
        let found = omdb
            .search(MediaKind::Show, "home improvement", None)
            .unwrap();
        assert_eq!(found[0].year, Some(1991));
        assert_eq!(found[0].imdb.as_deref(), Some("tt0101120"));
        let asked = requests.recv().unwrap();
        assert!(
            asked.contains("type=series&s=home%20improvement"),
            "{asked}"
        );

        let season = omdb.season("tt0101120", 1).unwrap();
        let names: Vec<_> = season.iter().map(|e| (e.number, e.name.as_str())).collect();
        assert_eq!(names, [(1, "Pilot"), (2, "Second"), (3, "")]);
        assert!(requests.recv().unwrap().contains("i=tt0101120&Season=1"));
    }

    #[test]
    fn names_too_short_to_search_are_asked_for_outright() {
        let (omdb, requests) = omdb(&[
            r#"{"Response":"False","Error":"Too many results."}"#,
            r#"{"Title":"Up","Year":"2009","Runtime":"96 min","Plot":"A house flies.",
                "imdbID":"tt1049413","Type":"movie","Response":"True"}"#,
            r#"{"Title":"Up","Year":"2009","Runtime":"96 min","imdbID":"tt1049413","Response":"True"}"#,
        ]);
        let found = omdb.search(MediaKind::Movie, "Up", Some(2009)).unwrap();
        assert_eq!((found[0].year, found.len()), (Some(2009), 1));
        requests.recv().unwrap();
        assert!(requests.recv().unwrap().contains("type=movie&y=2009&t=Up"));
        assert_eq!(omdb.runtime("tt1049413").unwrap(), Some(96));
    }

    #[test]
    fn nothing_found_is_not_an_error_but_others_are() {
        let missing = r#"{"Response":"False","Error":"Series not found!"}"#;
        let (omdb, _requests) = omdb(&[
            missing,
            missing,
            r#"{"Response":"False","Error":"Error getting data."}"#,
        ]);
        assert!(omdb.search(MediaKind::Show, "x", None).unwrap().is_empty());
        let error = omdb.search(MediaKind::Show, "x", None).unwrap_err();
        assert!(error.to_string().contains("Error getting data"));
    }
}
