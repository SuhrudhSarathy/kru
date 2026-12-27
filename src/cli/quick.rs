//! `kru add`: a task from one line (see [`kru::quick`]).

use anyhow::Result;
use clap::Args;
use clap_complete::ArgValueCompleter;
use kru::Store;

use super::{complete, json};

#[derive(Args)]
#[command(after_help = "\
The end of the line can set, in any order:
  a due date    today, fri, tomorrow 5pm, next week, 2026-10-12, 3d, in 2 hours
  a priority    high, medium, low
  a repeat      daily, weekdays, every mon, every 2 weeks, monthly
  a bucket      #home

Put the line in quotes: many shells drop everything after a bare #. A \\ before
a word keeps it as text: 'Turn the volume \\low'.")]
pub struct QuickArgs {
    /// The task, then its due date, priority, repeat and #bucket
    #[arg(required = true, value_name = "TEXT")]
    text: Vec<String>,

    /// Bucket to add to, unless the text names one [default: the active bucket]
    #[arg(short, long, add = ArgValueCompleter::new(complete::buckets))]
    bucket: Option<String>,
}

pub fn run(args: QuickArgs, store: &mut Store, as_json: bool) -> Result<()> {
    let quick = store.quick(&args.text.join(" "));
    let bucket = quick.bucket.clone().or(args.bucket);
    let id = store.add_task(bucket.as_deref(), quick.task()?)?;
    store.save()?;
    let entry = store.find(id)?;
    if as_json {
        json::print(json::entry(&entry));
        return Ok(());
    }
    let task = entry.task;
    println!(
        "Added task #{} to {}: {}",
        entry.num, entry.bucket.name, task.description
    );
    let set: Vec<String> = task
        .fields()
        .into_iter()
        .filter(|field| match field.key {
            "priority" => quick.priority.is_some(),
            "due" => task.due.is_some(),
            "repeat" => task.repeat.is_some(),
            _ => false,
        })
        .map(|field| format!("{}: {}", field.label.to_lowercase(), field.value.short()))
        .collect();
    if !set.is_empty() {
        println!("{}", set.join("; "));
    }
    Ok(())
}
