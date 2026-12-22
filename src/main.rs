//! `tohdoh`: a terminal task manager for TohdohBoard.
//!
//! TohdohBoard is a kanban-style board: **tasks** live in **contexts**
//! (swimlanes such as `work`) and **columns** (statuses such as `todo`,
//! `doing`, `done`). This crate is the command-line client; it reads and
//! writes the same JSON document as the web app and the backend.
//!
//! # Where the data lives
//!
//! * **Local file** (default): `~/.tohdohboard/data.json`. It is created with a
//!   default board (contexts `work`, `school`, `projects`; columns `todo`,
//!   `doing`, `done`) on first use.
//!   Archived tasks go to `archive.json` in the same directory.
//! * **Remote server**: set `TOHDOH_URL` to the backend's `/api/data` URL and
//!   every command reads and writes the board over HTTP instead (archive
//!   commands use the server's `/api/archive` endpoints, derived from that URL);
//!   the local files are not used.
//!
//! See [`storage`] for details.
//!
//! # Usage
//!
//! Contexts and columns are always referred to by their **id** (`todo`), never
//! by display name (`To Do`).
//!
//! ```text
//! # Optional: use a remote board instead of ~/.tohdohboard/data.json
//! export TOHDOH_URL="http://localhost:3001/api/data"
//!
//! tohdoh add "Write report" --context work --status todo "First draft"
//! tohdoh list --context work
//! tohdoh move 1a2b3c4d --status doing
//! tohdoh add "Pay rent" --context work --due 2026-12-01
//! tohdoh due 1a2b3c4d 2026-12-05       # or `none` to clear
//! tohdoh delete 1a2b3c4d
//! tohdoh archive done                  # archive everything in the done column
//! tohdoh archive list
//! tohdoh archive restore 1a2b3c4d
//! tohdoh add-context "Side Projects"   # id: side-projects
//! tohdoh add-column "In Review"        # id: in-review
//! ```
//!
//! Run `tohdoh --help` or `tohdoh <command> --help` for the options.
//!
//! # Code layout
//!
//! * [`models`]: the serde types of the board document.
//! * [`storage`]: loading and saving it, plus the archive (local files or
//!   remote server).
//! * [`resolve`]: turning an id prefix into exactly one task.
//! * [`archive`]: the `tohdoh archive` command group.
//! * this module: the [`clap`] command-line definition and the command
//!   implementations, all in [`run`].

#![warn(missing_docs)]

mod archive;
mod models;
mod resolve;
mod storage;
#[cfg(test)]
mod test_server;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use models::{Task, now, position_of, short_time};
use resolve::resolve_prefix;
use storage::{BoardChanged, Storage};
use uuid::Uuid;
use comfy_table::{Table, Color, Cell, Attribute};

/// Command-line interface of `tohdoh`.
///
/// The about text shown by `--help` is set explicitly on the `command`
/// attribute below.
#[derive(Parser)]
#[command(name = "tohdoh")]
#[command(about = "A native Rust terminal task manager for TohdohBoard", long_about = None)]
struct Cli {
    /// The subcommand to run.
    #[command(subcommand)]
    command: Commands,
}

/// The `tohdoh` subcommands.
///
/// Each variant doubles as the `--help` text of its subcommand: the first line
/// is the summary, the rest appears in `tohdoh <command> --help`.
#[derive(Subcommand, Clone)]
enum Commands {
    /// Add a task
    ///
    /// Create a task in the given context.
    ///
    /// The context and status must already exist (see `add-context` and
    /// `add-column`); the status defaults to `todo`. The task gets a fresh random
    /// id; use `list` to see its first 8 characters.
    Add {
        /// Task title
        title: String,
        /// Context id the task belongs to (e.g. `work`)
        #[arg(long)]
        context: String,
        /// Column id to put the task in (e.g. `todo`, `doing`, `done`)
        #[arg(long, default_value = "todo")]
        status: String,
        /// Due date as YYYY-MM-DD (optional)
        #[arg(long, value_parser = parse_due)]
        due: Option<String>,
        /// Longer description (optional; stored empty if omitted)
        description: Option<String>,
    },
    /// List tasks
    ///
    /// Prints a table of tasks (id prefix, title, context, status, due date,
    /// last update),
    /// sorted by context position and then column position. Tasks whose context
    /// or column is unknown count as position 0. Both filters take ids and may be combined.
    List {
        /// Only show tasks in this context id
        #[arg(long)]
        context: Option<String>,
        /// Only show tasks in this column id
        #[arg(long)]
        status: Option<String>,
    },
    /// Move a task
    ///
    /// Change the status and/or context of a task.
    ///
    /// TASK_ID is matched as a case-insensitive prefix of the full id and must identify exactly
    /// one task (an empty or ambiguous prefix is an error). With
    /// neither `--status` nor `--context` the task is left as is, except that its
    /// updated time is refreshed.
    Move {
        /// Task id, or the beginning of it (the first 8 characters shown by `list` suffice)
        task_id: String,
        /// Column id to move the task to
        #[arg(long)]
        status: Option<String>,
        /// Context id to move the task to
        #[arg(long)]
        context: Option<String>,
    },
    /// Delete a task
    ///
    /// Delete the task whose id starts with TASK_ID.
    ///
    /// TASK_ID must identify exactly one task: an empty prefix, or one matching
    /// several tasks, is an error that lists the candidates.
    Delete {
        /// Task id, or the beginning of it (the first 8 characters shown by `list` suffice)
        task_id: String,
    },
    /// Set or clear a task's due date
    ///
    /// DATE is `YYYY-MM-DD`, or `none` to remove the due date. TASK_ID must
    /// identify exactly one task.
    Due {
        /// Task id, or the beginning of it
        task_id: String,
        /// Due date (YYYY-MM-DD) or `none`
        #[arg(value_parser = parse_due)]
        date: String,
    },
    /// Add a context (swimlane)
    ///
    /// The id is the name lowercased, trimmed, with spaces replaced by `-`
    /// (`"Side Projects"` becomes `side-projects`); the name is stored as typed.
    /// Fails if a context with that id already exists. The new context is placed
    /// at position `count + 1`.
    AddContext {
        /// Display name; the id is derived from it
        name: String,
    },
    /// Add a column (status)
    ///
    /// The id is the name lowercased, trimmed, with spaces replaced by `-`
    /// (`"In Review"` becomes `in-review`); the name is stored as typed. Fails if
    /// a column with that id already exists. The new column is placed at position
    /// `count + 1`.
    AddColumn {
        /// Display name; the id is derived from it
        name: String,
    },
    /// Archive finished tasks, list or restore archived ones
    ///
    /// Archived tasks are kept out of the board but not deleted. Old done tasks
    /// are archived automatically by the server (see its config.toml); these
    /// commands archive on demand.
    Archive {
        /// What to do with the archive
        #[command(subcommand)]
        command: archive::ArchiveCommand,
    },
}

/// Checks a due date typed by the user: a real calendar date as `YYYY-MM-DD`
/// (kept as typed), or `none` (any case, returned as `none`). Used by both
/// `add --due` and `due`; dates already stored on tasks are never validated.
fn parse_due(s: &str) -> Result<String, String> {
    if s.eq_ignore_ascii_case("none") {
        return Ok("none".into());
    }
    match chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        Ok(d) if d.to_string() == s => Ok(s.into()),
        _ => Err(format!("'{s}' is not a valid date, expected YYYY-MM-DD (or `none`)")),
    }
}

/// How often a command is tried when the board keeps changing while it runs.
const MAX_ATTEMPTS: usize = 10;

/// Entry point: parses the command line and runs the command.
///
/// # Errors
///
/// Returns the command's error (printed by the runtime, exit code 1).
fn main() -> Result<()> {
    let cli = Cli::parse();
    run_with_retries(&Storage::new()?, &cli.command)
}

/// Runs the command, starting over with the latest board if it changed before
/// the command could save.
///
/// Repeating the whole command is safe because a refused save writes nothing,
/// and it means ids and names are checked against the latest board.
///
/// # Errors
///
/// See [`run`]. Fails with [`BoardChanged`] if the last attempt is refused too.
fn run_with_retries(storage: &Storage, command: &Commands) -> Result<()> {
    for _ in 1..MAX_ATTEMPTS {
        match run(storage, command.clone()) {
            Err(e) if e.is::<BoardChanged>() => continue,
            result => return result,
        }
    }
    run(storage, command.clone())
}

/// Loads the board, runs one command and saves the board if the command
/// changed it.
///
/// The board is loaded from [`Storage`] before any command runs (so a first run
/// in local mode creates the default board file even for `list`). Commands
/// save the whole document only after they succeed; `list` never saves.
///
/// # Errors
///
/// Returns an error if storage fails or a command is invalid: unknown context
/// or column id, no task matching the id prefix, or a duplicate context or column id.
fn run(storage: &Storage, command: Commands) -> Result<()> {
    let mut data = storage.load()?;

    match command {
        Commands::Add { title, context, status, due, description } => {
            if !data.contexts.iter().any(|c| c.id == context) {
                bail!("Context '{}' does not exist.", context);
            }
            if !data.columns.iter().any(|c| c.id == status) {
                bail!("Column status '{}' does not exist.", status);
            }

            let task = Task {
                id: Uuid::new_v4().to_string(),
                title,
                description: description.unwrap_or_default(),
                status,
                context_id: context.clone(),
                created_at: now(),
                updated_at: now(),
                due_date: due.filter(|d| d != "none"),
                extra: Default::default(),
            };

            let title = task.title.clone();
            data.tasks.push(task);
            storage.save(&data)?;
            println!("Added task: {title}");
        }
        Commands::List { context, status } => {
            let mut table = Table::new();
            table.set_header(vec![
                Cell::new("ID").add_attribute(Attribute::Bold).fg(Color::Cyan),
                Cell::new("Title").add_attribute(Attribute::Bold),
                Cell::new("Context").add_attribute(Attribute::Bold).fg(Color::Green),
                Cell::new("Status").add_attribute(Attribute::Bold).fg(Color::Yellow),
                Cell::new("Due").add_attribute(Attribute::Bold).fg(Color::Magenta),
                Cell::new("Updated").add_attribute(Attribute::Bold).fg(Color::DarkGrey),
            ]);

            // Sort contexts and columns by position for lookup
            let mut sorted_tasks = data.tasks.clone();
            
            sorted_tasks.sort_by(|a, b| {
                let ctx = |t: &Task| data.contexts.iter().find(|c| c.id == t.context_id).map_or(0.0, |c| position_of(&c.position));
                let col = |t: &Task| data.columns.iter().find(|c| c.id == t.status).map_or(0.0, |c| position_of(&c.position));

                ctx(a).total_cmp(&ctx(b)).then(col(a).total_cmp(&col(b)))
            });

            let filtered_tasks = sorted_tasks.iter().filter(|t| {
                let context_match = context.as_ref().is_none_or(|c| &t.context_id == c);
                let status_match = status.as_ref().is_none_or(|s| &t.status == s);
                context_match && status_match
            });

            for task in filtered_tasks {
                let short_id = task.id.chars().take(8).collect::<String>();
                table.add_row(vec![
                    short_id,
                    task.title.clone(),
                    task.context_id.clone(),
                    task.status.clone(),
                    task.due_date.clone().unwrap_or_default(),
                    short_time(&task.updated_at),
                ]);
            }

            println!("{}", table);
        }
        Commands::Move { task_id, status, context } => {
            let id = resolve_prefix(&data.tasks, &task_id)?;
            if let Some(s) = &status
                && !data.columns.iter().any(|c| &c.id == s)
            {
                bail!("Column '{}' does not exist.", s);
            }
            if let Some(c) = &context
                && !data.contexts.iter().any(|x| &x.id == c)
            {
                bail!("Context '{}' does not exist.", c);
            }
            let task = data.tasks.iter_mut().find(|t| t.id == id).expect("resolved id exists");
            if let Some(s) = status {
                task.status = s;
            }
            if let Some(c) = context {
                task.context_id = c;
            }
            task.updated_at = now();
            let title = task.title.clone();
            storage.save(&data)?;
            println!("Moved task '{title}'");
        }
        Commands::Due { task_id, date } => {
            let id = resolve_prefix(&data.tasks, &task_id)?;
            let task = data.tasks.iter_mut().find(|t| t.id == id).expect("resolved id exists");
            task.due_date = Some(date).filter(|d| d != "none");
            task.updated_at = now();
            let (title, due) = (task.title.clone(), task.due_date.clone());
            storage.save(&data)?;
            match due {
                Some(d) => println!("Task '{title}' is due {d}"),
                None => println!("Cleared due date of '{title}'"),
            }
        }
        Commands::Delete { task_id } => {
            let id = resolve_prefix(&data.tasks, &task_id)?;
            data.tasks.retain(|t| t.id != id);
            storage.save(&data)?;
            println!("Task deleted successfully.");
        }
        Commands::AddContext { name } => {
            let id = name.to_lowercase().trim().replace(' ', "-");
            if data.contexts.iter().any(|c| c.id == id) {
                bail!("Context with ID '{}' already exists.", id);
            }

            let context = models::Context {
                id: id.clone(),
                name,
                position: Some((data.contexts.len() as i64 + 1).into()),
                extra: Default::default(),
            };

            data.contexts.push(context);
            storage.save(&data)?;
            println!("Context '{}' added successfully.", id);
        }
        Commands::AddColumn { name } => {
            let id = name.to_lowercase().trim().replace(' ', "-");
            if data.columns.iter().any(|c| c.id == id) {
                bail!("Column with ID '{}' already exists.", id);
            }

            let column = models::Column {
                id: id.clone(),
                name,
                position: Some((data.columns.len() as i64 + 1).into()),
                extra: Default::default(),
            };

            data.columns.push(column);
            storage.save(&data)?;
            println!("Column '{}' added successfully.", id);
        }
        Commands::Archive { command } => archive::run(storage, &data, command)?,
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_server::{self, reply};
    use serde_json::json;

    /// The server's answer to a load: a board at version `etag` with one task.
    fn board_reply(etag: &str, task: &str) -> String {
        let board = json!({
            "tasks": [{
                "id": task, "title": task, "status": "todo", "contextId": "work",
                "createdAt": "", "updatedAt": ""
            }],
            "contexts": [{ "id": "work", "name": "Work" }],
            "columns": [{ "id": "todo", "name": "To Do" }]
        });
        reply("200 OK", &format!("ETag: \"{etag}\"\r\n"), &board.to_string())
    }

    fn add(title: &str) -> Commands {
        Commands::Add {
            title: title.into(),
            context: "work".into(),
            status: "todo".into(),
            due: None,
            description: None,
        }
    }

    #[test]
    fn refused_save_is_redone_on_the_latest_board() {
        let (url, requests) = test_server::start(vec![
            board_reply("v1", "old"),
            reply("412 Precondition Failed", "", ""),
            board_reply("v2", "theirs"),
            reply("200 OK", "", ""),
        ]);
        run_with_retries(&Storage::remote(url), &add("mine")).unwrap();

        let save = requests.iter().nth(3).unwrap();
        assert!(save.to_lowercase().contains("if-match: \"v2\""), "{save}");
        assert!(save.contains("theirs") && save.contains("mine"), "{save}");
        assert!(!save.contains("old"), "{save}");
    }

    #[test]
    fn gives_up_when_the_board_keeps_changing() {
        let replies = (0..MAX_ATTEMPTS)
            .flat_map(|_| [board_reply("v1", "a"), reply("412 Precondition Failed", "", "")])
            .collect();
        let (url, requests) = test_server::start(replies);
        let err = run_with_retries(&Storage::remote(url), &add("b")).unwrap_err();
        assert!(err.is::<BoardChanged>());
        assert_eq!(requests.iter().count(), 2 * MAX_ATTEMPTS);
    }

    #[test]
    fn other_errors_are_not_retried() {
        let (url, requests) = test_server::start(vec![
            board_reply("v1", "a"),
            reply("500 Internal Server Error", "", ""),
        ]);
        let err = run_with_retries(&Storage::remote(url), &add("b")).unwrap_err();
        assert!(err.to_string().contains("500"), "{err}");
        assert_eq!(requests.iter().count(), 2);
    }

    #[test]
    fn due_input_is_strict_and_none_clears() {
        assert_eq!(parse_due("2026-03-04").unwrap(), "2026-03-04");
        assert_eq!(parse_due("NONE").unwrap(), "none");
        for bad in ["", "2026-3-4", "2026-02-30", "tomorrow", "04/03/2026", "2026-03-04 "] {
            assert!(parse_due(bad).is_err(), "{bad}");
        }
    }
}
