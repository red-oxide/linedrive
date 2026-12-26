// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Looks names up online, on TMDb or OMDb.

use anyhow::{Context, Result, bail};
use linedrive_api::{Candidate, Episode, MediaKind};

use crate::{
    config::{Config, Service},
    omdb::Omdb,
    tmdb::Tmdb,
};

pub enum Lookup {
    Tmdb(Tmdb),
    Omdb(Omdb),
}

impl Lookup {
    /// The one that's asked for, or else the one there's a key for; TMDb if
    /// there are both, since it knows how long each episode is. `None`
    /// without a key.
    pub fn new(config: &Config) -> Result<Option<Self>> {
        let (tmdb, omdb) = (&config.tmdb.key_file, &config.omdb.key_file);
        let service = match (config.lookup, tmdb, omdb) {
            (Some(service), ..) => service,
            (None, Some(_), _) => Service::Tmdb,
            (None, None, Some(_)) => Service::Omdb,
            (None, None, None) => return Ok(None),
        };
        Ok(Some(match service {
            Service::Tmdb => {
                let key = tmdb
                    .as_ref()
                    .context("lookup is tmdb, but it has no key_file")?;
                Self::Tmdb(Tmdb::new(&config.tmdb, key)?)
            }
            Service::Omdb => {
                let key = omdb
                    .as_ref()
                    .context("lookup is omdb, but it has no key_file")?;
                Self::Omdb(Omdb::new(&config.omdb, key)?)
            }
        }))
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Tmdb(_) => "TMDb",
            Self::Omdb(_) => "OMDb",
        }
    }

    pub fn search(
        &self,
        kind: MediaKind,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<Candidate>> {
        match self {
            Self::Tmdb(tmdb) => tmdb.search(kind, query, year),
            Self::Omdb(omdb) => omdb.search(kind, query, year),
        }
    }

    /// Whether this one knows a title by either of these ids.
    pub fn knows(&self, tmdb: Option<u64>, imdb: Option<&str>) -> bool {
        match self {
            Self::Tmdb(_) => tmdb.is_some(),
            Self::Omdb(_) => imdb.is_some(),
        }
    }

    pub fn by_id(
        &self,
        kind: MediaKind,
        tmdb: Option<u64>,
        imdb: Option<&str>,
    ) -> Result<Candidate> {
        match (self, tmdb, imdb) {
            (Self::Tmdb(service), Some(id), _) => service.by_id(kind, id),
            (Self::Omdb(service), _, Some(id)) => service.by_id(kind, id),
            _ => bail!("{} doesn't know that id", self.name()),
        }
    }

    /// A movie's length in minutes.
    pub fn runtime(&self, movie: &Candidate) -> Result<Option<u32>> {
        match (self, movie.tmdb, &movie.imdb) {
            (Self::Tmdb(service), Some(id), _) => service.runtime(id),
            (Self::Omdb(service), _, Some(id)) => service.runtime(id),
            _ => Ok(None),
        }
    }

    /// A season's episodes; none if this one doesn't know the show's id.
    pub fn season(
        &self,
        tmdb: Option<u64>,
        imdb: Option<&str>,
        season: u16,
    ) -> Result<Vec<Episode>> {
        match (self, tmdb, imdb) {
            (Self::Tmdb(service), Some(id), _) => service.season(id, season),
            (Self::Omdb(service), _, Some(id)) => service.season(id, season),
            _ => Ok(vec![]),
        }
    }
}
