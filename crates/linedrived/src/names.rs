// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Name templates, such as `{title}< ({year})>/{title}`.
//!
//! `{field}` is filled in, and `{field:02}` padded with zeros. A part in
//! angle brackets, which can't be in file names anyway, is left out when a
//! field in it is empty. `{{` and `}}` are plain braces. Slashes make folders;
//! `.mkv` is added.

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

/// What fields a template may use, and which it can't do without.
struct Rules {
    fields: &'static [&'static str],
    needs: &'static [&'static str],
}

const MOVIE: Rules = Rules {
    fields: &["title", "year", "tmdb", "imdb"],
    needs: &["title"],
};
const EPISODE: Rules = Rules {
    fields: &[
        "title", "year", "tmdb", "imdb", "season", "episode", "last", "name",
    ],
    needs: &["title", "season", "episode"],
};
const EXTRA: Rules = Rules {
    fields: &["title", "year", "tmdb", "imdb", "name"],
    needs: &["title", "name"],
};

/// A title or name longer than this is cut, so whole names stay under the
/// 255 bytes most filesystems take.
const LONGEST: usize = 90;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    Field { name: String, width: usize },
    Optional(Vec<Piece>),
}

/// One template: the pieces of each folder, then of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template(Vec<Vec<Piece>>);

/// How things are named in the library.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Names {
    #[serde(deserialize_with = "movie")]
    pub movie: Template,
    #[serde(deserialize_with = "episode")]
    pub episode: Template,
    #[serde(deserialize_with = "extra")]
    pub extra: Template,
}

impl Default for Names {
    fn default() -> Self {
        let parse = |text, rules| Template::parse(text, rules).expect("the defaults are valid");
        Self {
            movie: parse(
                "{title}< ({year})>< [tmdbid-{tmdb}]>< [imdbid-{imdb}]>/{title}< ({year})>< [tmdbid-{tmdb}]>< [imdbid-{imdb}]>",
                &MOVIE,
            ),
            episode: parse(
                "{title}< ({year})>< [tmdbid-{tmdb}]>< [imdbid-{imdb}]>/Season {season:02}/\
                 {title}< ({year})> S{season:02}E{episode:02}<-E{last:02}>< - {name}>",
                &EPISODE,
            ),
            extra: parse(
                "{title}< ({year})>< [tmdbid-{tmdb}]>< [imdbid-{imdb}]>/extras/{name}",
                &EXTRA,
            ),
        }
    }
}

fn read<'de, D: serde::Deserializer<'de>>(from: D, rules: &Rules) -> Result<Template, D::Error> {
    let text = String::deserialize(from)?;
    Template::parse(&text, rules)
        .map_err(|e| serde::de::Error::custom(format!("the name {text:?}: {e:#}")))
}

fn movie<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Template, D::Error> {
    read(from, &MOVIE)
}

fn episode<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Template, D::Error> {
    read(from, &EPISODE)
}

fn extra<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Template, D::Error> {
    read(from, &EXTRA)
}

impl Template {
    fn parse(text: &str, rules: &Rules) -> Result<Self> {
        let mut parts = Vec::new();
        for part in text.split('/') {
            let mut rest = part;
            let pieces = pieces(&mut rest, rules, false)?;
            ensure!(!part.trim().is_empty(), "it has an empty folder or file");
            ensure!(
                !part.trim().chars().all(|c| c == '.'),
                "\"{part}\" isn't a name"
            );
            parts.push(pieces);
        }
        for need in rules.needs {
            let always = |p: &Piece| matches!(p, Piece::Field { name, .. } if name == need);
            ensure!(
                parts.iter().flatten().any(always),
                "it needs {{{need}}}, outside angle brackets"
            );
        }
        Ok(Self(parts))
    }

    /// Fills it in: the folders, then the file without its extension. `None`
    /// if a part of it comes out empty.
    pub fn render(&self, field: &dyn Fn(&str) -> Option<String>) -> Option<Vec<String>> {
        self.0
            .iter()
            .map(|pieces| {
                let text = fill(pieces, field).0;
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let text = text.trim_matches([' ', '.']).to_owned();
                (!text.is_empty()).then_some(text)
            })
            .collect()
    }
}

/// Reads pieces up to the end, or the `>` that closes an optional part.
fn pieces(rest: &mut &str, rules: &Rules, optional: bool) -> Result<Vec<Piece>> {
    let mut out = Vec::new();
    loop {
        let end = rest.find(['{', '}', '<', '>']).unwrap_or(rest.len());
        let (text, after) = rest.split_at(end);
        if !text.is_empty() {
            ensure!(
                !text.contains(['\\', ':', '*', '?', '"', '|']) && !text.contains(char::is_control),
                "\"{text}\" has characters file names can't have"
            );
            out.push(Piece::Text(text.to_owned()));
        }
        let Some(mark) = after.chars().next() else {
            ensure!(!optional, "a < is never closed, or has a / before its >");
            *rest = after;
            return Ok(out);
        };
        *rest = &after[1..];
        // Doubled, a brace is itself.
        if "{}".contains(mark) && rest.starts_with(mark) {
            *rest = &rest[1..];
            out.push(Piece::Text(mark.to_string()));
            continue;
        }
        match mark {
            '{' => {
                let (field, after) = rest.split_once('}').context("a { is never closed")?;
                *rest = after;
                out.push(parse_field(field, rules)?);
            }
            '<' => {
                ensure!(!optional, "angle brackets can't go inside each other");
                let inner = pieces(rest, rules, true)?;
                ensure!(
                    inner.iter().any(|p| matches!(p, Piece::Field { .. })),
                    "a part in angle brackets has no {{field}} in it"
                );
                out.push(Piece::Optional(inner));
            }
            '>' if optional => return Ok(out),
            other => bail!("there's a {other} with nothing to close"),
        }
    }
}

fn parse_field(text: &str, rules: &Rules) -> Result<Piece> {
    let (name, width) = match text.split_once(':') {
        Some((name, width)) => {
            let width = width
                .strip_prefix('0')
                .and_then(|w| w.parse().ok())
                .filter(|w| (1..=9).contains(w))
                .with_context(|| format!("{{{text}}} should be like {{{name}:02}}"))?;
            (name, width)
        }
        None => (text, 0),
    };
    ensure!(
        rules.fields.contains(&name),
        "there's no {{{name}}}; it can use {{{}}}",
        rules.fields.join("}, {")
    );
    Ok(Piece::Field {
        name: name.to_owned(),
        width,
    })
}

/// The text, and whether every field in it had a value.
fn fill(pieces: &[Piece], field: &dyn Fn(&str) -> Option<String>) -> (String, bool) {
    let mut out = String::new();
    let mut whole = true;
    for piece in pieces {
        match piece {
            Piece::Text(text) => out += text,
            Piece::Field { name, width } => {
                let value = safe(&field(name).unwrap_or_default());
                whole &= !value.is_empty();
                out += &format!("{value:0>width$}", width = *width);
            }
            Piece::Optional(inner) => {
                if let (text, true) = fill(inner, field) {
                    out += &text;
                }
            }
        }
    }
    (out, whole)
}

/// Takes out what file names can't have, on Windows clients too. What's left
/// has no slash, so a title can't leave its folder.
pub fn safe(value: &str) -> String {
    let cleaned: String = value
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
    while cleaned.len() > LONGEST {
        cleaned.pop();
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(template: &str, fields: &[(&str, &str)]) -> Option<String> {
        let field = |name: &str| {
            let found = fields.iter().find(|(n, _)| *n == name);
            found.map(|(_, value)| (*value).to_owned())
        };
        Template::parse(template, &EPISODE)
            .unwrap()
            .render(&field)
            .map(|parts| parts.join("/"))
    }

    #[test]
    fn fields_padding_and_optional_parts() {
        let template = "{title}< ({year})>/S{season:02}E{episode:03}<-{last:03}>< - {name}>";
        let mut fields = vec![("title", "S.W.A.T."), ("season", "1"), ("episode", "12")];
        assert_eq!(
            render(template, &fields).unwrap(),
            "S.W.A.T/S01E012",
            "trailing dots go"
        );
        fields.extend([("year", "2017"), ("last", "13"), ("name", "Who? Me: 1/2")]);
        assert_eq!(
            render(template, &fields).unwrap(),
            "S.W.A.T. (2017)/S01E012-013 - Who Me - 1-2"
        );
        let plex = "{title}< {{tmdb-{year}}}> {season}{episode}";
        assert_eq!(render(plex, &fields).unwrap(), "S.W.A.T. {tmdb-2017} 112");
    }

    #[test]
    fn long_names_are_cut_but_keep_their_numbers() {
        let long = "é".repeat(300);
        let fields = [
            ("title", long.as_str()),
            ("season", "1"),
            ("episode", "2"),
            ("name", &long),
        ];
        let name = render("{title} S{season}E{episode} {name}", &fields).unwrap();
        assert!(name.contains(" S1E2 ") && name.len() < 230, "{name}");
    }

    #[test]
    fn nothing_leaves_the_library() {
        let fields = |title| [("title", title), ("season", "1"), ("episode", "1")];
        let template = "{title}/{season}/{episode}";
        assert_eq!(render(template, &fields("..")), None);
        assert_eq!(
            render(template, &fields("../../etc")).unwrap(),
            "-..-etc/1/1"
        );
    }

    #[test]
    fn mistakes_are_explained() {
        for (template, says) in [
            ("{title}", "needs {season}"),
            ("{title}<{season}>{episode}", "needs {season}, outside"),
            ("{titel}", "no {titel}; it can use {title}, {year}"),
            ("{title:2}", "like {title:02}"),
            ("{title", "{ is never closed"),
            ("<{title}", "< is never closed"),
            ("<{title}/{season}>", "/ before its >"),
            ("<<{title}>>", "inside each other"),
            ("<x>{title}", "no {field}"),
            ("{title}>", "nothing to close"),
            ("/{title}", "empty folder"),
            ("../{title}", "isn't a name"),
            ("{title}: {season}", "can't have"),
        ] {
            let error = Template::parse(template, &EPISODE).unwrap_err().to_string();
            assert!(error.contains(says), "{template}: {error}");
        }
    }
}
