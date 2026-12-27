use std::io::{self, IsTerminal, Write};

use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use clap_complete::ArgValueCompleter;
use kru::Store;
use kru::config::Config;
use kru::task::{Priority, Status, Task};
use kru::utils::due::{self, Snooze};
use uuid::Uuid;

use super::{FieldInput, complete, json, output};

#[derive(Subcommand)]
pub enum TaskCommand {
    /// Add a task to a bucket (the bucket must exist). Set its fields with
    /// the flags below; a description is required.
    Add {
        /// Bucket to add to [default: the active bucket]
        #[arg(short, long, add = ArgValueCompleter::new(complete::buckets))]
        bucket: Option<String>,

        /// Make it a subtask of this task (which can't be a subtask itself)
        #[arg(long, value_name = "TASK", conflicts_with = "bucket", add = ArgValueCompleter::new(complete::parents))]
        parent: Option<String>,
    },

    /// List tasks; done tasks are hidden unless --all or --status done
    #[command(visible_alias = "ls")]
    List(ListArgs),

    /// Show every detail of a task
    Show {
        #[arg(help = TASK_HELP, add = ArgValueCompleter::new(complete::tasks))]
        task: String,
    },

    /// Change a task's fields with the flags below
    #[command(visible_alias = "edit")]
    Mark {
        #[arg(help = TASK_HELP, add = ArgValueCompleter::new(complete::tasks))]
        task: String,
    },

    /// Show, add to or replace a task's context (extra notes)
    Ctx {
        #[arg(help = TASK_HELP, add = ArgValueCompleter::new(complete::tasks))]
        task: String,

        /// New context, replacing all of the old (asks first unless --force)
        #[arg(conflicts_with = "append")]
        text: Option<String>,

        /// Add this as a new line instead of replacing the context
        #[arg(short, long)]
        append: Option<String>,

        /// Replace the context without asking
        #[arg(short, long)]
        force: bool,
    },

    /// Open a task's markdown notes file in your editor, creating it if needed
    Md {
        #[arg(help = TASK_HELP, add = ArgValueCompleter::new(complete::tasks))]
        task: String,

        /// Print the file's path instead of opening it (implied by --json)
        #[arg(long, conflicts_with = "remove")]
        path: bool,

        /// Delete the file (asks first unless --force)
        #[arg(long)]
        remove: bool,

        /// Delete without asking
        #[arg(short, long, requires = "remove")]
        force: bool,
    },

    /// Mark one or more tasks as done, with their subtasks
    Done {
        #[arg(required = true, help = TASKS_HELP, add = ArgValueCompleter::new(complete::open_tasks))]
        tasks: Vec<String>,
    },

    /// Push one or more tasks to tomorrow, or to next Monday with --next-week.
    /// A task due later than today moves on from its due date
    Snooze {
        #[arg(required = true, help = TASKS_HELP, add = ArgValueCompleter::new(complete::open_tasks))]
        tasks: Vec<String>,

        /// Push to next Monday instead of tomorrow
        #[arg(short = 'w', long)]
        next_week: bool,
    },

    /// Move a task to another bucket, with its subtasks. A subtask moved on
    /// its own becomes a separate task
    #[command(visible_alias = "mv")]
    Move {
        #[arg(help = TASK_HELP, add = ArgValueCompleter::new(complete::tasks))]
        task: String,

        /// Destination bucket
        #[arg(short, long, add = ArgValueCompleter::new(complete::buckets))]
        bucket: String,
    },

    /// Remove one or more tasks, with their subtasks
    #[command(visible_alias = "rm")]
    Remove {
        #[arg(required = true, help = TASKS_HELP, add = ArgValueCompleter::new(complete::tasks))]
        tasks: Vec<String>,
    },
}

impl TaskCommand {
    /// Whether the command can change tasks (`md` may, through the editor).
    pub fn changes_data(&self) -> bool {
        !matches!(self, TaskCommand::List(_) | TaskCommand::Show { .. })
    }
}

const TASK_HELP: &str = "Task number or id (or the start of an id), as shown by `kru task list`";
const TASKS_HELP: &str = "Task numbers or ids (or the start of ids)";

#[derive(Args)]
pub struct ListArgs {
    /// Only tasks in this bucket
    #[arg(short, long, add = ArgValueCompleter::new(complete::buckets))]
    bucket: Option<String>,

    /// Only tasks with this status
    #[arg(short, long)]
    status: Option<Status>,

    /// Only tasks with this priority
    #[arg(short, long)]
    priority: Option<Priority>,

    /// Only tasks whose description contains this text
    #[arg(short = 'q', long)]
    query: Option<String>,

    /// Only the subtasks of this task
    #[arg(long, value_name = "TASK", add = ArgValueCompleter::new(complete::parents))]
    parent: Option<String>,

    /// Include done tasks
    #[arg(short, long)]
    all: bool,
}

/// Runs a `kru task …` command. `fields` are the field flags given to
/// `add` or `mark`; `as_json` prints JSON instead of text.
pub fn run(
    command: TaskCommand,
    store: &mut Store,
    fields: &[FieldInput],
    as_json: bool,
) -> Result<()> {
    match command {
        TaskCommand::Add { bucket, parent } => {
            let mut task = Task::new("");
            for (key, input) in fields {
                task.set(key, input)?;
            }
            let id = match parent {
                Some(parent) => store.add_subtask(store.resolve(&parent)?, task)?,
                None => store.add_task(bucket.as_deref(), task)?,
            };
            store.save()?;
            let entry = store.find(id)?;
            if as_json {
                json::print(json::entry(&entry));
            } else if let Some(parent) = entry.parent() {
                println!(
                    "Added subtask #{} to \"{}\".",
                    entry.num, parent.description
                );
            } else {
                println!("Added task #{} to {}.", entry.num, entry.bucket.name);
            }
        }

        TaskCommand::List(args) => list(store, args, as_json)?,

        TaskCommand::Show { task } => {
            let entry = store.find(store.resolve(&task)?)?;
            if as_json {
                json::print(json::entry(&entry));
            } else {
                output::print_task_details(store, &entry);
            }
        }

        TaskCommand::Mark { task } => {
            if fields.is_empty() {
                bail!(
                    "nothing to change; pass any of {}",
                    super::fields::flag_list()
                );
            }
            let id = store.resolve(&task)?;
            let changes = store.edit_task(id, fields)?;
            let next = store.take_repeated();
            store.save()?;
            let num = store.find(id)?.num;
            if as_json {
                let changes: Vec<_> = changes.iter().map(json::change).collect();
                let task = json::entry(&store.find(id)?);
                let mut result = serde_json::json!({ "task": task, "changes": changes });
                if let Some((_, next)) = next.first() {
                    result["next"] = json::entry(&store.find(*next)?);
                }
                json::print(result);
                return Ok(());
            }
            if changes.is_empty() {
                println!("#{num}: nothing changed.");
            }
            for change in changes {
                println!("#{num} {change}");
            }
            print_next(store, &next)?;
        }

        TaskCommand::Ctx {
            task,
            text,
            append,
            force,
        } => {
            let id = store.resolve(&task)?;
            let entry = store.find(id)?;
            let (num, current) = (entry.num, entry.task.ctx.clone());
            let input = match (append, text) {
                (Some(line), _) => entry.task.ctx_with_line(&line),
                (None, Some(text)) => {
                    if !current.is_empty() && !force {
                        require_terminal("replacing the context", as_json)?;
                        eprintln!("Context of #{num} now:");
                        for line in current.lines() {
                            eprintln!("  {line}");
                        }
                        if !ask("Replace it?")? {
                            println!("Context of #{num} left as it was.");
                            return Ok(());
                        }
                    }
                    text
                }
                (None, None) => {
                    if as_json {
                        json::print(json::entry(&entry));
                    } else if current.is_empty() {
                        println!(
                            "#{num} has no context. Add some with `kru task ctx {num} -a <text>`."
                        );
                    } else {
                        println!("{current}");
                    }
                    return Ok(());
                }
            };

            let changes = store.edit_task(id, &[("ctx", input)])?;
            store.save()?;
            let entry = store.find(id)?;
            if as_json {
                let changes: Vec<_> = changes.iter().map(json::change).collect();
                json::print(serde_json::json!({ "task": json::entry(&entry), "changes": changes }));
            } else if changes.is_empty() {
                println!("#{num}: nothing changed.");
            } else if entry.task.ctx.is_empty() {
                println!("Cleared the context of #{}.", entry.num);
            } else {
                println!("Context of #{}:\n{}", entry.num, entry.task.ctx);
            }
        }

        TaskCommand::Md {
            task,
            path,
            remove,
            force,
        } => {
            let id = store.resolve(&task)?;
            let entry = store.find(id)?;
            let num = entry.num;
            let private = store.is_private(entry.bucket.header.id);
            if remove {
                if entry.task.mdpath.is_none() {
                    bail!("#{num} has no markdown file");
                }
                // Private notes have no file; name what goes instead.
                let file = store.md_path(id)?;
                let what = match &file {
                    Some(file) => file.display().to_string(),
                    None => format!("the notes of #{num}"),
                };
                if !force {
                    require_terminal("deleting the markdown file", as_json)?;
                    if !ask(&format!("Delete {what}?"))? {
                        println!("Kept {what}.");
                        return Ok(());
                    }
                }
                store.remove_md(id)?;
                store.save()?;
                if as_json {
                    let task = json::entry(&store.find(id)?);
                    json::print(serde_json::json!({ "task": task, "removed": file }));
                } else {
                    println!("Deleted {what}.");
                }
                return Ok(());
            }

            if private {
                // Encrypted notes have no lasting path to hand out; they
                // only open in the editor, through a temporary copy.
                if path || as_json {
                    return Err(kru::Error::PrivateNotes.into());
                }
                let edit = store.begin_notes(id)?;
                let edited = crate::editor::open(&Config::load()?.editor(), &edit.path);
                store.end_notes(edit)?;
                store.save()?;
                edited?;
                println!("Saved the notes of #{num} (encrypted).");
                return Ok(());
            }

            let (file, created) = store.attach_md(id)?;
            store.save()?;
            if as_json {
                let task = json::entry(&store.find(id)?);
                json::print(serde_json::json!({ "task": task, "path": file, "created": created }));
            } else if path {
                println!("{}", file.display());
            } else {
                crate::editor::open(&Config::load()?.editor(), &file)?;
            }
        }

        TaskCommand::Done { tasks } => {
            let asked = resolve(store, &tasks)?;
            // Their open subtasks are done with them.
            let affected = with_subtasks(store, &asked, |task| !task.is_done())?;
            for (_, id) in &asked {
                store.edit_task(*id, &[("status", "done")])?;
            }
            let next = store.take_repeated();
            store.save()?;
            let done: Vec<_> = affected
                .iter()
                .map(|(_, id)| store.find(*id))
                .collect::<kru::Result<_>>()?;
            if as_json {
                let mut tasks = json::entries(&done);
                for (task, entry) in tasks.as_array_mut().into_iter().flatten().zip(&done) {
                    let next = next.iter().find(|(id, _)| *id == entry.task.header.id);
                    if let Some((_, next)) = next {
                        task["next"] = json::entry(&store.find(*next)?);
                    }
                }
                json::print(tasks);
            } else {
                for entry in done {
                    println!("Done #{} {}", entry.num, entry.task.description);
                }
                print_next(store, &next)?;
            }
        }

        TaskCommand::Snooze { tasks, next_week } => {
            let to = if next_week {
                Snooze::NextWeek
            } else {
                Snooze::Tomorrow
            };
            let asked = resolve(store, &tasks)?;
            for (_, id) in &asked {
                store.snooze_task(*id, to)?;
            }
            store.save()?;
            let snoozed: Vec<_> = asked
                .iter()
                .map(|(_, id)| store.find(*id))
                .collect::<kru::Result<_>>()?;
            if as_json {
                json::print(json::entries(&snoozed));
            } else {
                for entry in snoozed {
                    let due = entry.task.due.map(due::format).unwrap_or_default();
                    println!("#{} {} is now due {due}", entry.num, entry.task.description);
                }
            }
        }

        TaskCommand::Move { task, bucket } => {
            let id = store.resolve(&task)?;
            store.move_task(id, &bucket)?;
            store.save()?;
            let entry = store.find(id)?;
            if as_json {
                json::print(json::entry(&entry));
            } else {
                println!(
                    "Moved task to {}; it is now #{}.",
                    entry.bucket.name, entry.num
                );
            }
        }

        TaskCommand::Remove { tasks } => {
            let asked = resolve(store, &tasks)?;
            // Describe them all before removing anything, since removal
            // renumbers the tasks after it.
            let mut ids = Vec::new();
            let mut removed = Vec::new();
            for (num, id) in with_subtasks(store, &asked, |_| true)? {
                let entry = store.find(id)?;
                ids.push(id);
                removed.push(if as_json {
                    json::entry(&entry)
                } else {
                    format!("Removed #{num} {}", entry.task.description).into()
                });
            }
            store.remove_tasks(&ids)?;
            store.save()?;
            if as_json {
                json::print(removed.into());
            } else {
                for line in removed.iter().filter_map(|line| line.as_str()) {
                    println!("{line}");
                }
            }
        }
    }
    Ok(())
}

/// Says when the tasks after finished repeating ones are due.
fn print_next(store: &Store, next: &[(Uuid, Uuid)]) -> Result<()> {
    for (_, id) in next {
        let entry = store.find(*id)?;
        let due = entry.task.due.map(due::format).unwrap_or_default();
        println!(
            "Next #{} {} is due {due}",
            entry.num, entry.task.description
        );
    }
    Ok(())
}

/// Prints the tasks matching the filters, most urgent first (open tasks
/// before done ones). Done tasks are hidden unless `--all` or `--status`
/// is given.
fn list(store: &Store, args: ListArgs, as_json: bool) -> Result<()> {
    let bucket = match &args.bucket {
        Some(name) => Some(store.bucket(name)?.header.id),
        None => None,
    };
    let parent = match &args.parent {
        Some(task) => Some(store.resolve(task)?),
        None => None,
    };
    let query = args.query.map(|q| q.to_lowercase());
    let show_done = args.all || args.status.is_some();

    let mut hidden_done = 0;
    let mut entries: Vec<_> = store
        .entries()
        .filter(|e| bucket.is_none_or(|id| e.bucket.header.id == id))
        .filter(|e| parent.is_none_or(|id| e.parent().is_some_and(|parent| parent.header.id == id)))
        .filter(|e| args.status.is_none_or(|s| e.task.status == s))
        .filter(|e| args.priority.is_none_or(|p| e.task.priority == p))
        .filter(|e| {
            query
                .as_deref()
                .is_none_or(|q| e.task.description.to_lowercase().contains(q))
        })
        .filter(|e| {
            let hide = !show_done && e.task.is_done();
            hidden_done += usize::from(hide);
            !hide
        })
        .collect();
    entries.sort_by(|a, b| {
        a.task
            .is_done()
            .cmp(&b.task.is_done())
            .then_with(|| a.task.cmp_urgency(b.task))
    });

    if as_json {
        json::print(json::entries(&entries));
        return Ok(());
    }
    if store.buckets().next().is_none() {
        println!("No buckets yet. Create one with `kru bucket add <name>`.");
    } else if entries.is_empty() {
        println!("No tasks.");
    } else {
        output::print_tasks(entries);
    }
    if hidden_done > 0 {
        println!("({hidden_done} done task(s) hidden; use --all to show them)");
    }
    Ok(())
}

/// Resolves task references (numbers or ids) to `(number, id)` pairs,
/// deduplicated and in number order, failing on any that doesn't resolve.
/// Everything is resolved before anything changes, since changes can shift
/// task numbers.
fn resolve(store: &Store, references: &[String]) -> Result<Vec<(usize, Uuid)>> {
    let mut resolved = Vec::new();
    for reference in references {
        let id = store.resolve(reference)?;
        resolved.push((store.find(id)?.num, id));
    }
    resolved.sort_unstable();
    resolved.dedup();
    Ok(resolved)
}

/// `tasks` and those of their subtasks that match `keep`, in number order.
fn with_subtasks(
    store: &Store,
    tasks: &[(usize, Uuid)],
    keep: impl Fn(&Task) -> bool,
) -> Result<Vec<(usize, Uuid)>> {
    let mut all = tasks.to_vec();
    for (_, id) in tasks {
        for task in store.find(*id)?.subtasks().filter(|task| keep(task)) {
            all.push((store.find(task.header.id)?.num, task.header.id));
        }
    }
    all.sort_unstable();
    all.dedup();
    Ok(all)
}

/// Fails, with a hint to pass `--force`, if `action` can't be confirmed
/// interactively: with `--json` or when stdin isn't a terminal. Keeps
/// scripts from hanging on a question nobody will answer.
fn require_terminal(action: &str, as_json: bool) -> Result<()> {
    if as_json || !io::stdin().is_terminal() {
        bail!("{action} needs confirmation; pass --force to do it without asking");
    }
    Ok(())
}

/// Asks `question` on the terminal; anything but y/yes means no. Call
/// [`require_terminal`] first.
fn ask(question: &str) -> Result<bool> {
    eprint!("{question} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}
