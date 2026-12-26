// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Looks names up on TMDb.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use linedrive_api::{Candidate, Episode, MediaKind};
use serde::{Deserialize, de::DeserializeOwned};

use crate::config;

pub struct Tmdb {
    agent: ureq::Agent,
    url: String,
    key: String,
    language: String,
}

#[derive(Deserialize)]
struct Results {
    results: Vec<Found>,
}

#[derive(Deserialize)]
struct Found {
    id: u64,
    #[serde(alias = "name")]
    title: String,
    #[serde(alias = "first_air_date")]
    release_date: Option<String>,
    overview: Option<String>,
}

#[derive(Deserialize)]
struct Details {
    runtime: Option<u32>,
}

#[derive(Deserialize)]
struct Season {
    episodes: Vec<SeasonEpisode>,
}

#[derive(Deserialize)]
struct SeasonEpisode {
    episode_number: u16,
    name: Option<String>,
    runtime: Option<u16>,
}

impl Found {
    fn into_candidate(self, kind: MediaKind) -> Candidate {
        Candidate {
            kind,
            tmdb: self.id,
            title: self.title,
            year: self
                .release_date
                .and_then(|d| d.get(..4).and_then(|y| y.parse().ok())),
            overview: self.overview.unwrap_or_default(),
        }
    }
}

fn folder(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "movie",
        MediaKind::Show => "tv",
    }
}

impl Tmdb {
    /// `None` when no key is configured.
    pub fn new(config: &config::Tmdb) -> Result<Option<Self>> {
        let Some(file) = &config.key_file else {
            return Ok(None);
        };
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        Ok(Some(Self {
            agent,
            url: config.url.trim_end_matches('/').to_owned(),
            key: config::read_secret(file)?,
            language: config.language.clone(),
        }))
    }

    fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T> {
        let mut request = self
            .agent
            .get(format!("{}/{path}", self.url))
            .query("language", &self.language);
        for (name, value) in query {
            request = request.query(name, value);
        }
        // Read access tokens are JWTs; API keys are 32 hex digits.
        request = if self.key.starts_with("ey") {
            request.header("Authorization", format!("Bearer {}", self.key))
        } else {
            request.query("api_key", &self.key)
        };
        match request.call() {
            Ok(mut response) => response
                .body_mut()
                .read_json()
                .context("TMDb sent an answer I can't read"),
            Err(ureq::Error::StatusCode(401)) => bail!("TMDb refused the key"),
            // The error can quote the address, which may hold the key.
            Err(e) => bail!("TMDb: {}", e.to_string().replace(&self.key, "…")),
        }
    }

    pub fn search(
        &self,
        kind: MediaKind,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<Candidate>> {
        let year = year.map(|y| y.to_string());
        let mut params = vec![("query", query)];
        if let Some(year) = &year {
            params.push(match kind {
                MediaKind::Movie => ("year", year),
                MediaKind::Show => ("first_air_date_year", year),
            });
        }
        let found: Results = self.get(&format!("search/{}", folder(kind)), &params)?;
        Ok(found
            .results
            .into_iter()
            .take(10)
            .map(|f| f.into_candidate(kind))
            .collect())
    }

    pub fn by_id(&self, kind: MediaKind, id: u64) -> Result<Candidate> {
        let found: Found = self.get(&format!("{}/{id}", folder(kind)), &[])?;
        Ok(found.into_candidate(kind))
    }

    /// A movie's length in minutes.
    pub fn runtime(&self, id: u64) -> Result<Option<u32>> {
        let details: Details = self.get(&format!("movie/{id}"), &[])?;
        Ok(details.runtime.filter(|&m| m > 0))
    }

    pub fn season(&self, id: u64, season: u16) -> Result<Vec<Episode>> {
        let season: Season = self.get(&format!("tv/{id}/season/{season}"), &[])?;
        Ok(season
            .episodes
            .into_iter()
            .map(|e| Episode {
                number: e.episode_number,
                name: e.name.unwrap_or_default(),
                minutes: e.runtime.filter(|&m| m > 0),
            })
            .collect())
    }
}
