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
    /// The one that's asked for, or else the one there's a key for; OMDb if
    /// there are both. `None` without a key.
    pub fn new(config: &Config) -> Result<Option<Self>> {
        let (tmdb, omdb) = (&config.tmdb.key_file, &config.omdb.key_file);
        let service = match (config.lookup, tmdb, omdb) {
            (Some(service), ..) => service,
            (None, _, Some(_)) => Service::Omdb,
            (None, Some(_), None) => Service::Tmdb,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omdb_comes_first_unless_told_otherwise() {
        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), "k3y").unwrap();
        let key = key.path().display();
        let (tmdb, omdb) = (
            format!("[tmdb]\nkey_file='{key}'\n"),
            format!("[omdb]\nkey_file='{key}'\n"),
        );
        let pick = |top: &str, keys: &str| {
            let config = format!(
                "state_dir='a'\nstaging_dir='b'\n{top}\n[library]\nmovies='m'\nshows='s'\n{keys}"
            );
            let lookup = Lookup::new(&toml::from_str(&config).unwrap());
            lookup.map(|l| l.map(|l| l.name()))
        };
        let both = format!("{tmdb}{omdb}");
        assert_eq!(pick("", &both).unwrap(), Some("OMDb"));
        assert_eq!(pick("lookup='tmdb'", &both).unwrap(), Some("TMDb"));
        assert_eq!(pick("", &tmdb).unwrap(), Some("TMDb"));
        assert_eq!(pick("", "").unwrap(), None);
        assert!(pick("lookup='tmdb'", &omdb).is_err());
    }
}
