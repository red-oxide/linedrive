// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Draws the app, in the terminal's own colors.

use linedrive_api::{
    Activity, Assignment, DriveState, Job, Media, MediaKind, Snapshot, Stage, Title, TitleState,
    clock, gigabytes,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Cell, Clear, Padding, Paragraph, Row, Table, TableState, Wrap},
};

use crate::app::{App, Ask, Popup};

const SELECTED: Style = Style::new().add_modifier(Modifier::REVERSED);

pub fn draw(frame: &mut Frame, app: &App) {
    let [top, middle, bottom] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    header(frame, app, top);
    match (&app.snapshot, app.job()) {
        (Some(snapshot), Some(job)) => job_view(frame, app, snapshot, job, middle),
        (Some(snapshot), None) => list(frame, app, snapshot, middle),
        (None, _) => {}
    }
    footer(frame, app, bottom);
    if let Some(popup) = &app.popup {
        draw_popup(frame, app, popup);
    }
}

fn header(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec!["linedrive".bold().red(), "  ".into()];
    if let Some(e) = &app.offline {
        spans.push(e.as_str().yellow());
    } else if let Some(snapshot) = &app.snapshot {
        for drive in &snapshot.drives {
            let name = drive.path.file_name().unwrap_or_default();
            spans.push(format!("{}: ", name.to_string_lossy()).dim());
            spans.push(match &drive.state {
                DriveState::Empty => "no disc".into(),
                DriveState::Loading => "loading".cyan(),
                DriveState::Scanning => "reading the disc, which takes a minute or two".cyan(),
                DriveState::Job { id } => match snapshot.jobs.iter().find(|j| j.id == *id) {
                    Some(job) => job.name().into(),
                    None => "disc in".into(),
                },
                DriveState::Failed { message } => message.clone().red(),
            });
            spans.push("  ".into());
        }
    } else {
        spans.push("connecting".dim());
    }
    frame.render_widget(Line::from(spans), area);
}

fn footer(frame: &mut Frame, app: &App, area: Rect) {
    let line = if let Some(e) = &app.error {
        Line::from(e.as_str()).red()
    } else if !app.waiting.is_empty() {
        Line::from("working…").cyan()
    } else {
        let failed = app.job().is_some_and(|j| j.failure().is_some());
        let left_out = app
            .job()
            .is_some_and(|j| j.titles.iter().any(|t| t.left_out.is_some()));
        let keys = match app.job().map(Job::stage) {
            None => "enter open   o eject   R read again   D forget   ? keys   q quit",
            Some(Stage::Review) => {
                "a approve   s search   S season   space skip   [ ] swap   + - episode   ? keys"
            }
            Some(Stage::Confirm) => {
                "a file them   S number from   [ ] swap   + - episode   t listen again   ? keys"
            }
            Some(Stage::Match) => "a don't wait, file them   c cancel   L log   q back",
            Some(Stage::Done) if left_out => "r try what was left out again   L log   q back",
            Some(Stage::Done) => "L log   q back",
            Some(Stage::Cancelled) => "r reopen   L log   q back",
            Some(_) if failed => {
                "r retry   R rip again   space go on without it   c cancel   L log   q back"
            }
            Some(_) => "r retry   R rip again   c cancel   L log   q back",
        };
        Line::from(keys).dim()
    };
    frame.render_widget(line, area);
}

fn color(job: &Job) -> Color {
    match job.stage() {
        _ if job.failure().is_some() => Color::Red,
        Stage::Review | Stage::Confirm => Color::Yellow,
        Stage::Done => Color::Green,
        Stage::Cancelled => Color::DarkGray,
        _ => Color::Cyan,
    }
}

fn progress(activity: &Activity) -> String {
    let doing = match activity.stage {
        Stage::Rip => "ripping",
        Stage::Encode => "encoding",
        Stage::Match => "listening to the episodes",
        _ => "filing",
    };
    let eta = activity
        .eta_seconds
        .map(|s| format!(", {} left", clock(s)))
        .unwrap_or_default();
    format!("{doing} {:.0}%{eta}", activity.percent)
}

/// How a job is doing, in a few words.
pub fn job_status(snapshot: &Snapshot, job: &Job) -> String {
    let running: Vec<String> = snapshot
        .activity
        .iter()
        .filter(|a| a.job == job.id)
        .map(progress)
        .collect();
    if !running.is_empty() {
        return running.join("; ");
    }
    if let Some(failure) = job.failure() {
        return format!("failed to {}: {}", failure.stage.label(), failure.message);
    }
    let in_drive = snapshot
        .drives
        .iter()
        .any(|d| d.state == DriveState::Job { id: job.id });
    match job.stage() {
        Stage::Review => "ready to check".into(),
        Stage::Rip if !in_drive => "put the disc back in to go on ripping".into(),
        Stage::Rip => "about to rip".into(),
        Stage::Encode => "waiting to encode".into(),
        Stage::Match => "waiting to check the episodes".into(),
        Stage::Confirm => "check the episode numbers".into(),
        Stage::File => "waiting to file".into(),
        Stage::Done => {
            let left_out: Vec<String> = job
                .titles
                .iter()
                .filter(|t| t.left_out.is_some())
                .map(|t| t.index.to_string())
                .collect();
            if left_out.is_empty() {
                "in the library".into()
            } else {
                format!("in the library, without title {}", left_out.join(", "))
            }
        }
        Stage::Cancelled => "cancelled".into(),
    }
}

fn list(frame: &mut Frame, app: &App, snapshot: &Snapshot, area: Rect) {
    if snapshot.jobs.is_empty() {
        frame.render_widget(Paragraph::new("Put a disc in to start.").dim(), area);
        return;
    }
    let rows = snapshot.jobs.iter().map(|job| {
        let done = job
            .wanted()
            .filter(|t| t.state == TitleState::Filed)
            .count();
        Row::new([
            Cell::from(job.id.to_string()).dim(),
            Cell::from(job.name()),
            Cell::from(job.disc.kind.label()).dim(),
            Cell::from(format!("{done}/{}", job.wanted().count())).dim(),
            Cell::from(job_status(snapshot, job)).fg(color(job)),
        ])
    });
    let widths = [
        Constraint::Length(3),
        Constraint::Fill(2),
        Constraint::Length(7),
        Constraint::Length(5),
        Constraint::Fill(3),
    ];
    let table = Table::new(rows, widths)
        .column_spacing(2)
        .row_highlight_style(SELECTED);
    let mut state = TableState::new().with_selected(app.selected_job);
    frame.render_stateful_widget(table, area, &mut state);
}

fn assignment(title: &Title, media: Option<&Media>) -> String {
    match &title.assignment {
        Assignment::Skip if title.left_out.is_some() => "failed, left out".into(),
        Assignment::Skip => match &title.known_as {
            Some(name) => format!("skip ({name})"),
            None => "skip".into(),
        },
        Assignment::Movie => "the movie".into(),
        Assignment::Extra { name } => format!("extra: {name}"),
        Assignment::Episode {
            season,
            number,
            last,
        } => {
            let mut text = format!("S{season:02}E{number:02}");
            if let Some(last) = last {
                text += &format!("-E{last:02}");
            }
            let name = media
                .filter(|m| m.season == Some(*season))
                .and_then(|m| m.episodes.iter().find(|e| e.number == *number));
            if let Some(episode) = name {
                text += &format!("  {}", episode.name);
            }
            text
        }
    }
}

fn job_view(frame: &mut Frame, app: &App, snapshot: &Snapshot, job: &Job, area: Rect) {
    let mut about = vec![
        Line::from(vec![
            job.name().bold(),
            "  ".into(),
            job_status(snapshot, job).fg(color(job)),
        ]),
        Line::from(format!(
            "{} \"{}\"   {}",
            job.disc.kind.label(),
            job.disc.label,
            if job.keep_original {
                "keeping the original video"
            } else {
                "will be encoded"
            }
        ))
        .dim(),
    ];
    let asking = matches!(job.stage(), Stage::Review | Stage::Confirm);
    if asking {
        about.extend(job.notes.iter().map(|n| Line::from(n.as_str()).yellow()));
    }
    for title in job.wanted() {
        if let Some(e) = &title.error {
            let again = if e.retry_at.is_some() {
                " (will try again by itself)"
            } else {
                ""
            };
            about.push(Line::from(format!("Title {}: {}{again}", title.index, e.message)).red());
        }
    }
    about.push(Line::default());
    let about = Paragraph::new(about).wrap(Wrap { trim: true });
    let height = (about.line_count(area.width) as u16).min(area.height / 2);
    let [top, table_area, detail] = Layout::vertical([
        Constraint::Length(height),
        Constraint::Fill(1),
        Constraint::Length(2),
    ])
    .areas(area);
    frame.render_widget(about, top);

    let header = Row::new(["", "length", "size", "chap", "source", "becomes"]).dim();
    let rows = job.titles.iter().map(|t| {
        let now = snapshot
            .activity
            .iter()
            .find(|a| (a.job, a.title) == (job.id, t.index));
        let mut becomes = assignment(t, job.media.as_ref());
        if t.wanted() && !t.sure && asking {
            becomes += "  ?";
        }
        if let Some(a) = now {
            becomes += &format!("  ({})", progress(a));
        } else if t.wanted() && !asking {
            becomes += match t.state {
                TitleState::Pending => "",
                TitleState::Ripped => "  (ripped)",
                TitleState::Encoded => "  (ready to file)",
                TitleState::Filed => "  (filed)",
            };
        }
        let style = if !t.wanted() {
            Style::new().add_modifier(Modifier::DIM)
        } else if t.error.is_some() {
            Style::new().fg(Color::Red)
        } else if !t.sure && asking {
            Style::new().fg(Color::Yellow)
        } else {
            Style::new()
        };
        Row::new([
            Cell::from(Line::from(t.index.to_string()).right_aligned()),
            Cell::from(Line::from(clock(t.seconds.into())).right_aligned()),
            Cell::from(Line::from(gigabytes(t.bytes)).right_aligned()),
            Cell::from(Line::from(t.chapters.to_string()).right_aligned()),
            Cell::from(t.source.clone()),
            Cell::from(becomes),
        ])
        .style(style)
    });
    let widths = [
        Constraint::Length(3),
        Constraint::Length(7),
        Constraint::Length(8),
        Constraint::Length(4),
        Constraint::Length(13),
        Constraint::Fill(1),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(2)
        .row_highlight_style(SELECTED);
    let mut state = TableState::new().with_selected(app.selected_title);
    frame.render_stateful_widget(table, table_area, &mut state);

    if let Some(t) = app.title() {
        let text = format!(
            "{}   {}   {} subtitle tracks",
            t.resolution,
            t.audio.join(", "),
            t.subtitles
        );
        frame.render_widget(
            Paragraph::new(vec![Line::default(), Line::from(text).dim()]),
            detail,
        );
    }
}

/// A box in the middle of the screen.
fn popup_area(frame: &mut Frame, title: &str, width: u16, height: u16) -> Rect {
    let area = frame
        .area()
        .centered(Constraint::Max(width), Constraint::Max(height + 2));
    let block = Block::bordered()
        .title(format!(" {title} "))
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    inner
}

fn kind_name(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "movie",
        MediaKind::Show => "show",
    }
}

const HELP: &[(&str, &str)] = &[
    ("a", "approve, and start ripping"),
    ("s", "search for what the disc is"),
    ("n", "type the name yourself: Title (Year)"),
    ("S", "set the season, and the first episode if you like"),
    ("space", "skip a title, also one that failed; or take it"),
    ("+ -", "change the episode number"),
    ("[ ]", "swap with the title above or below"),
    ("2", "two episodes in one title, or just one"),
    ("x", "file it as an extra"),
    ("e", "encode, or keep the original video"),
    ("t", "check a show's episodes by listening again"),
    ("r", "retry what failed or was left out; reopen a job"),
    ("R", "rip what failed again, from the disc"),
    ("c", "cancel the job"),
    ("L", "the job's log"),
    ("o  R", "eject; read the disc again (from the list)"),
    ("D", "forget a finished job (from the list)"),
];

fn draw_popup(frame: &mut Frame, app: &App, popup: &Popup) {
    match popup {
        Popup::Help => {
            let area = popup_area(frame, "Keys", 62, HELP.len() as u16);
            let lines: Vec<Line> = HELP
                .iter()
                .map(|(key, does)| Line::from(vec![format!("{key:<7}").cyan(), (*does).into()]))
                .collect();
            frame.render_widget(Paragraph::new(lines), area);
        }
        Popup::Input { ask, text } => {
            let (title, hint) = match ask {
                Ask::Search(kind) => (
                    format!("Search for a {}", kind_name(*kind)),
                    "Add a year in brackets to narrow it. Tab: movie or show",
                ),
                Ask::Name(kind) => (
                    format!("Name of the {}", kind_name(*kind)),
                    "Title (Year). Tab: movie or show",
                ),
                Ask::Season => (
                    "Season".to_owned(),
                    "3, or 3 5 to start at episode 5 of season 3",
                ),
                Ask::Extra => ("Name of the extra".to_owned(), "Enter to save"),
            };
            let area = popup_area(frame, &title, 62, 2);
            let lines = vec![
                Line::from(vec![Span::raw(text.as_str()), "█".into()]),
                Line::from(hint).dim(),
            ];
            frame.render_widget(Paragraph::new(lines), area);
        }
        Popup::Results { found, selected } => {
            let rows = found.len() as u16;
            let area = popup_area(frame, "Which one?", 76, rows + 4);
            let [top, below] =
                Layout::vertical([Constraint::Length(rows), Constraint::Fill(1)]).areas(area);
            let table = Table::new(
                found.iter().map(|c| {
                    let year = c.year.map(|y| y.to_string()).unwrap_or_default();
                    Row::new([year, c.title.clone()])
                }),
                [Constraint::Length(4), Constraint::Fill(1)],
            )
            .column_spacing(2)
            .row_highlight_style(SELECTED);
            let mut state = TableState::new().with_selected(*selected);
            frame.render_stateful_widget(table, top, &mut state);
            let overview = Paragraph::new(format!("\n{}", found[*selected].overview))
                .wrap(Wrap { trim: true })
                .dim();
            frame.render_widget(overview, below);
        }
        Popup::Approve { replace } => {
            let Some(job) = app.job() else { return };
            let wanted = job.wanted().count();
            let bytes = job.wanted().map(|t| t.bytes).sum();
            let unsure = job.wanted().filter(|t| !t.sure).count();
            let ripped = job.stage() != Stage::Review;
            let mut lines = vec![
                Line::from(job.name()).bold(),
                Line::from(format!(
                    "{wanted} title{} to {}, {}",
                    if wanted == 1 { "" } else { "s" },
                    if ripped { "file" } else { "rip" },
                    gigabytes(bytes)
                )),
            ];
            if unsure > 0 {
                lines.push(Line::from(format!("{unsure} still a guess (marked ?)")).yellow());
            }
            if *replace {
                lines.push(Line::from("Will replace files already in the library").red());
            }
            lines.push(Line::default());
            lines.push(Line::from("enter start   r replace existing   esc back").dim());
            let area = popup_area(
                frame,
                if ripped { "File this?" } else { "Rip this?" },
                56,
                lines.len() as u16,
            );
            frame.render_widget(Paragraph::new(lines), area);
        }
        Popup::Cancel => {
            let area = popup_area(frame, "Cancel this job?", 56, 2);
            let lines = vec![
                Line::from("Anything ripped but not yet filed is deleted."),
                Line::from("enter cancel the job   esc keep it").dim(),
            ];
            frame.render_widget(Paragraph::new(lines), area);
        }
        Popup::Log { text, up } => {
            let size = frame.area();
            let area = popup_area(
                frame,
                "Log",
                size.width.saturating_sub(4),
                size.height.saturating_sub(4),
            );
            let text = if text.is_empty() {
                "Nothing yet."
            } else {
                text
            };
            let log = Paragraph::new(text).wrap(Wrap { trim: false });
            // Start at the end; `up` scrolls back from there.
            let end = (log.line_count(area.width) as u16).saturating_sub(area.height);
            frame.render_widget(log.scroll((end.saturating_sub(*up), 0)), area);
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::app::tests::{app, press};

    fn screen(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn the_list_says_how_each_job_is_doing() {
        let text = screen(&app(), 100, 10);
        assert!(text.contains("Night Train (2011), season 2"), "{text}");
        assert!(text.contains("ready to check"), "{text}");
        assert!(text.contains("encoding 42%, 12:34 left"), "{text}");
    }

    #[test]
    fn the_review_shows_names_guesses_and_notes() {
        let mut app = app();
        press(&mut app, "\n");
        let text = screen(&app, 100, 20);
        assert!(text.contains("S02E01  Departures"), "{text}");
        assert!(text.contains("S02E02  The Switchyard  ?"), "{text}");
        assert!(text.contains("skip (Gag Reel)"), "{text}");
        assert!(text.contains("are guesses"), "{text}");
    }

    #[test]
    fn every_popup_fits_any_terminal() {
        for keys in ["\n?", "\na", "\nar", "\nc", "\ns", "\nx", "\nS"] {
            let mut app = app();
            press(&mut app, keys);
            for (width, height) in [(100, 30), (40, 10), (5, 3), (1, 1)] {
                screen(&app, width, height);
            }
        }
        let mut app = app();
        press(&mut app, "\n");
        app.popup = Some(Popup::Log {
            text: "a\n".repeat(100) + "last line",
            up: 0,
        });
        assert!(screen(&app, 60, 20).contains("last line"));
        screen(&app, 1, 1);
    }
}
