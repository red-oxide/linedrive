// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Finds an episode's subtitles: in a folder first, then on OpenSubtitles,
//! which allows few downloads a day. Whatever is downloaded goes in the
//! folder, and is never downloaded again.

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use linedrive_api::Media;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;

use crate::{
    config::{self, OpenSubtitles},
    names,
};

/// They allow five requests a second.
const PACE: Duration = Duration::from_millis(250);

pub struct Subtitles {
    folder: PathBuf,
    language: String,
    service: Option<Service>,
}

struct Service {
    agent: ureq::Agent,
    url: String,
    key: String,
    login: Option<(String, String)>,
}

/// The day's downloads are used up.
#[derive(Debug)]
pub struct OutOfDownloads;

impl std::fmt::Display for OutOfDownloads {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("OpenSubtitles allows no more downloads today")
    }
}

impl std::error::Error for OutOfDownloads {}

#[derive(Deserialize)]
struct Login {
    token: String,
}

#[derive(Deserialize)]
struct Found {
    data: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    attributes: Attributes,
}

#[derive(Deserialize)]
struct Attributes {
    #[serde(default)]
    foreign_parts_only: Option<bool>,
    #[serde(default)]
    machine_translated: Option<bool>,
    #[serde(default)]
    ai_translated: Option<bool>,
    #[serde(default)]
    files: Vec<SubtitleFile>,
}

#[derive(Deserialize)]
struct SubtitleFile {
    file_id: u64,
}

#[derive(Deserialize)]
struct Download {
    link: String,
}

impl Subtitles {
    pub fn new(folder: PathBuf, language: &str, service: Option<&OpenSubtitles>) -> Result<Self> {
        let service = service
            .map(|config| {
                let agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(30)))
                    .build()
                    .into();
                let login = match (&config.username, &config.password_file) {
                    (Some(name), Some(file)) => Some((name.clone(), config::read_secret(file)?)),
                    (None, None) => None,
                    _ => bail!("OpenSubtitles needs both a username and a password, or neither"),
                };
                Ok(Service {
                    agent,
                    url: config.url.trim_end_matches('/').to_owned(),
                    key: config::read_secret(&config.key_file)?,
                    login,
                })
            })
            .transpose()?;
        Ok(Self {
            folder,
            language: language.to_owned(),
            service,
        })
    }

    fn path(&self, media: &Media, season: u16, episode: u16) -> PathBuf {
        self.folder
            .join(names::safe(&media.full_name()).trim_matches('.'))
            .join(format!("S{season:02}E{episode:02}.srt"))
    }

    /// Whether getting an episode's would use up a download.
    pub fn costs(&self, media: &Media, season: u16, episode: u16) -> bool {
        !self.path(media, season, episode).exists()
    }

    /// An episode's subtitles, or `None` if there aren't any.
    pub fn get(
        &self,
        session: &mut Session,
        media: &Media,
        season: u16,
        episode: u16,
    ) -> Result<Option<String>> {
        let path = self.path(media, season, episode);
        if let Ok(text) = fs::read(&path) {
            return Ok(Some(String::from_utf8_lossy(&text).into_owned()));
        }
        let Some(service) = &self.service else {
            return Ok(None);
        };
        let Some(text) = service.fetch(session, media, season, episode, &self.language)? else {
            return Ok(None);
        };
        save(&path, &text).with_context(|| format!("saving {}", path.display()))?;
        Ok(Some(text))
    }
}

fn save(path: &Path, text: &str) -> Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("new");
    fs::write(&new, text)?;
    Ok(fs::rename(new, path)?)
}

/// The login, kept while one disc is worked on.
#[derive(Default)]
pub struct Session {
    token: Option<String>,
}

impl Service {
    fn read<T: DeserializeOwned>(
        &self,
        response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<T> {
        match response {
            Ok(mut response) => response
                .body_mut()
                .read_json()
                .context("OpenSubtitles sent an answer I can't read"),
            Err(ureq::Error::StatusCode(406)) => Err(OutOfDownloads.into()),
            Err(ureq::Error::StatusCode(401)) => bail!("OpenSubtitles refused the login"),
            Err(ureq::Error::StatusCode(403)) => bail!("OpenSubtitles refused the request"),
            Err(e) => bail!("OpenSubtitles: {e}"),
        }
    }

    fn fetch(
        &self,
        session: &mut Session,
        media: &Media,
        season: u16,
        episode: u16,
        language: &str,
    ) -> Result<Option<String>> {
        thread::sleep(PACE);
        // In alphabetical order, or they redirect.
        let (season, episode) = (season.to_string(), episode.to_string());
        let mut request = self
            .agent
            .get(format!("{}/subtitles", self.url))
            .header("Api-Key", &self.key)
            .query("episode_number", &episode)
            .query("languages", language)
            .query("order_by", "download_count");
        // They write IMDb ids as plain numbers.
        let imdb = media.imdb.as_deref().map(|id| {
            id.trim_start_matches("tt")
                .trim_start_matches('0')
                .to_owned()
        });
        request = match (media.tmdb, imdb) {
            (Some(id), _) => request.query("parent_tmdb_id", id.to_string()),
            (None, Some(id)) => request.query("parent_imdb_id", id),
            (None, None) => request.query("query", media.title.to_lowercase()),
        };
        let found: Found = self.read(request.query("season_number", &season).call())?;
        let file = found
            .data
            .into_iter()
            .map(|e| e.attributes)
            .filter(|a| {
                [a.foreign_parts_only, a.machine_translated, a.ai_translated]
                    .iter()
                    .all(|flag| *flag != Some(true))
            })
            .find_map(|a| a.files.first().map(|f| f.file_id));
        let Some(file) = file else {
            return Ok(None);
        };

        if session.token.is_none()
            && let Some((name, password)) = &self.login
        {
            thread::sleep(PACE);
            let login: Login = self.read(
                self.agent
                    .post(format!("{}/login", self.url))
                    .header("Api-Key", &self.key)
                    .header("Accept", "application/json")
                    .header("Content-Type", "application/json")
                    // Not send_json, which sends it in chunks.
                    .send(json!({ "username": name, "password": password }).to_string()),
            )?;
            session.token = Some(login.token);
        }
        thread::sleep(PACE);
        let mut request = self
            .agent
            .post(format!("{}/download", self.url))
            .header("Api-Key", &self.key)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json");
        if let Some(token) = &session.token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let download: Download =
            self.read(request.send(json!({ "file_id": file, "sub_format": "srt" }).to_string()))?;
        // The link needs no key, so it isn't given one.
        let bytes = self
            .agent
            .get(&download.link)
            .call()
            .and_then(|mut r| r.body_mut().read_to_vec())
            .map_err(|e| anyhow::anyhow!("downloading subtitles: {e}"))?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

#[cfg(test)]
pub mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::mpsc,
    };

    use linedrive_api::MediaKind;

    use super::*;

    /// Answers one request with each reply, and passes on what was asked.
    pub fn server(replies: Vec<(u16, String)>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::channel();
        let link = url.clone();
        thread::spawn(move || {
            for (status, reply) in replies {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let (mut request, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    request += &line;
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                request += &String::from_utf8(body).unwrap();
                sender.send(request).unwrap();
                let reply = reply.replace("HERE", &link);
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        (url, requests)
    }

    fn media() -> Media {
        Media {
            kind: MediaKind::Show,
            title: "Show".into(),
            year: Some(1991),
            tmdb: Some(42),
            imdb: None,
            season: Some(1),
            episodes: vec![],
        }
    }

    fn subtitles(folder: &Path, url: String) -> Subtitles {
        fs::write(folder.join("key"), "k3y\n").unwrap();
        fs::write(folder.join("password"), "hunter2\n").unwrap();
        let service = OpenSubtitles {
            key_file: folder.join("key"),
            username: Some("me".into()),
            password_file: Some(folder.join("password")),
            url,
        };
        Subtitles::new(folder.join("subs"), "en", Some(&service)).unwrap()
    }

    #[test]
    fn downloads_once_and_keeps_it() {
        let found = r#"{"data":[
            {"attributes":{"foreign_parts_only":true,"files":[{"file_id":1}]}},
            {"attributes":{"machine_translated":true,"files":[{"file_id":2}]}},
            {"attributes":{"files":[]}},
            {"attributes":{"files":[{"file_id":3,"file_name":"x"}]}}]}"#;
        let (url, requests) = server(vec![
            (200, found.into()),
            (200, r#"{"token":"t0ken","status":200}"#.into()),
            (200, r#"{"link":"HERE/file","remaining":19}"#.into()),
            (200, "1\n00:00:01,000 --> 00:00:02,000\nHello\n".into()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let subtitles = subtitles(dir.path(), url);
        assert!(subtitles.costs(&media(), 1, 2));
        let mut session = Session::default();
        let mut get = || {
            subtitles
                .get(&mut session, &media(), 1, 2)
                .unwrap()
                .unwrap()
        };
        assert!(get().contains("Hello"));

        let search = requests.recv().unwrap();
        let wanted = "GET /subtitles?episode_number=2&languages=en&order_by=download_count\
                      &parent_tmdb_id=42&season_number=1 ";
        assert!(search.starts_with(wanted), "{search}");
        assert!(search.to_lowercase().contains("api-key: k3y"));
        assert!(requests.recv().unwrap().contains(r#""password":"hunter2""#));
        let download = requests.recv().unwrap();
        assert!(download.contains(r#""file_id":3"#), "{download}");
        assert!(download.contains("Bearer t0ken"));
        let file = requests.recv().unwrap();
        assert!(!file.contains("t0ken") && !file.contains("k3y"), "{file}");

        // The server is gone, so this can only be the kept copy.
        assert!(get().contains("Hello"));
        assert!(!subtitles.costs(&media(), 1, 2));
        assert!(dir.path().join("subs/Show (1991)/S01E02.srt").exists());
    }

    #[test]
    fn asks_by_imdb_id_too() {
        let (url, requests) = server(vec![(200, r#"{"data":[]}"#.into())]);
        let dir = tempfile::tempdir().unwrap();
        let subtitles = subtitles(dir.path(), url);
        let media = Media {
            tmdb: None,
            imdb: Some("tt0101120".into()),
            ..media()
        };
        let found = subtitles.get(&mut Session::default(), &media, 1, 1);
        assert_eq!(found.unwrap(), None);
        let search = requests.recv().unwrap();
        assert!(search.contains("&parent_imdb_id=101120&"), "{search}");
    }

    #[test]
    fn none_listed_and_none_left_are_told_apart() {
        let (url, _requests) = server(vec![
            (200, r#"{"data":[]}"#.into()),
            (
                200,
                r#"{"data":[{"attributes":{"files":[{"file_id":3}]}}]}"#.into(),
            ),
            (200, r#"{"token":"t"}"#.into()),
            (406, "{}".into()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let subtitles = subtitles(dir.path(), url);
        let mut session = Session::default();
        assert_eq!(subtitles.get(&mut session, &media(), 1, 1).unwrap(), None);
        let error = subtitles.get(&mut session, &media(), 1, 2).unwrap_err();
        assert!(error.is::<OutOfDownloads>(), "{error:#}");
    }
}
