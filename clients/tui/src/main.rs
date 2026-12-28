// SPDX-FileCopyrightText: 2026 Chris Palmer <chris@red-oxide.org>
// SPDX-License-Identifier: GPL-3.0-only

//! Terminal client for linedrived: check a disc, approve it, watch it go.

use std::{path::PathBuf, sync::mpsc, thread, time::Duration};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use linedrive_api::{Client, DEFAULT_SOCKET, Request, Response, Snapshot};
use ratatui::crossterm::event::{self, Event, KeyEvent, KeyEventKind};

mod app;
mod ui;

use app::App;

/// Check discs, rip them, and watch them go. Opens the terminal interface
/// when run without a command.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// The daemon's socket.
    #[arg(long, env = "LINEDRIVE_SOCKET", default_value = DEFAULT_SOCKET, global = true)]
    socket: PathBuf,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show the drives and jobs.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Start ripping a disc that's ready to check.
    Approve {
        job: u32,
        /// Replace files already in the library.
        #[arg(long)]
        replace: bool,
    },
    /// Try what failed again, or reopen a cancelled job.
    Retry {
        job: u32,
        /// Rip what failed again, from the disc.
        #[arg(long)]
        rip: bool,
    },
    /// Go on without what failed. `retry` brings it back.
    Skip {
        job: u32,
        /// Only this title.
        title: Option<u32>,
    },
    /// Check a show's episode numbers by listening again.
    Listen { job: u32 },
    /// Stop a job and delete what isn't filed yet.
    Cancel { job: u32 },
    /// Forget a finished or cancelled job.
    Remove { job: u32 },
    /// Open the tray.
    Eject { drive: Option<PathBuf> },
    /// Read the disc again.
    Rescan { drive: Option<PathBuf> },
    /// Show a job's log.
    Log {
        job: u32,
        #[arg(short = 'n', long, default_value_t = 100)]
        lines: usize,
    },
}

fn print_status(snapshot: &Snapshot) {
    for drive in &snapshot.drives {
        let state = match &drive.state {
            linedrive_api::DriveState::Empty => "no disc".into(),
            linedrive_api::DriveState::Loading => "loading".into(),
            linedrive_api::DriveState::Scanning => "reading the disc".into(),
            linedrive_api::DriveState::Job { id } => format!("job {id}"),
            linedrive_api::DriveState::Failed { message } => message.clone(),
        };
        println!("{}: {state}", drive.path.display());
    }
    for job in &snapshot.jobs {
        println!(
            "{:>4}  {}: {}",
            job.id,
            job.name(),
            ui::job_status(snapshot, job)
        );
    }
}

fn run(client: &Client, command: Command) -> Result<()> {
    let request = match command {
        Command::Status { json } => {
            let snapshot = client.status()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                print_status(&snapshot);
            }
            return Ok(());
        }
        Command::Approve { job, replace } => Request::Approve { job, replace },
        Command::Retry { job, rip } => Request::Retry { job, rip },
        Command::Skip { job, title } => Request::Skip { job, title },
        Command::Listen { job } => Request::Listen { job },
        Command::Cancel { job } => Request::Cancel { job },
        Command::Remove { job } => Request::Remove { job },
        Command::Eject { drive } => Request::Eject { drive },
        Command::Rescan { drive } => Request::Rescan { drive },
        Command::Log { job, lines } => Request::Log { job, lines },
    };
    if let Response::Log(text) = client.send(&request)? {
        println!("{text}");
    }
    Ok(())
}

enum Message {
    Key(KeyEvent),
    Redraw,
    News(Result<Snapshot, String>),
    Answer(Result<Response, String>),
}

/// Runs the interface. Keys, news and answers arrive from their own threads,
/// so a slow search or library never freezes it.
fn interface(client: &Client) -> Result<()> {
    let (sender, messages) = mpsc::channel();
    let (requests, outbox) = mpsc::channel::<Request>();

    let keys = sender.clone();
    thread::spawn(move || {
        while let Ok(event) = event::read() {
            let message = match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => Message::Key(key),
                Event::Resize(..) => Message::Redraw,
                _ => continue,
            };
            if keys.send(message).is_err() {
                return;
            }
        }
    });
    let (poller, news) = (client.clone(), sender.clone());
    thread::spawn(move || {
        while news
            .send(Message::News(poller.status().map_err(|e| format!("{e:#}"))))
            .is_ok()
        {
            thread::sleep(Duration::from_millis(500));
        }
    });
    let requester = client.clone();
    thread::spawn(move || {
        for request in outbox {
            let answer = requester.send(&request).map_err(|e| format!("{e:#}"));
            // Show what it changed straight away.
            let status = requester.status().map_err(|e| format!("{e:#}"));
            if sender.send(Message::Answer(answer)).is_err()
                || sender.send(Message::News(status)).is_err()
            {
                return;
            }
        }
    });

    let mut terminal = ratatui::try_init().context("setting up the terminal")?;
    let mut app = App::default();
    let result = (|| -> Result<()> {
        while !app.quit {
            terminal.draw(|frame| ui::draw(frame, &app))?;
            match messages.recv()? {
                Message::Key(key) => {
                    for request in app.key(key) {
                        requests.send(request)?;
                    }
                }
                Message::Redraw => {}
                Message::News(news) => app.update(news),
                Message::Answer(answer) => app.answer(answer),
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}

fn main() {
    let args = Args::parse();
    let client = Client::new(args.socket);
    let result = match args.command {
        Some(command) => run(&client, command),
        None => interface(&client),
    };
    if let Err(e) = result {
        eprintln!("linedrive: {e:#}");
        std::process::exit(1);
    }
}
