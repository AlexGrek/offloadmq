use std::io::{self, Write};

use anyhow::{Result, bail};
use owo_colors::OwoColorize;

use crate::client::{Client, TaskQuery};
use crate::config::Config;
use crate::models::{TaskSummary, TasksOverview};
use crate::output;

/// Parse a CLI priority argument (`0`..=`3` or `low`/`regular`/`high`/`critical`).
pub fn parse_priority(raw: &str) -> Result<u8> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "low" => Ok(0),
        "1" | "regular" => Ok(1),
        "2" | "high" => Ok(2),
        "3" | "critical" => Ok(3),
        _ => bail!("invalid priority {raw:?}: expected 0|low, 1|regular, 2|high, or 3|critical"),
    }
}

/// Find one task by (cap, id) across all four buckets and report which queue/
/// bucket it lives in — there's no server-side get-by-id, only the full list.
fn find_task<'a>(
    tasks: &'a TasksOverview,
    cap: &str,
    id: &str,
) -> Option<(&'static str, bool, &'a TaskSummary)> {
    let buckets: [(&'static str, bool, &Vec<TaskSummary>); 4] = [
        ("urgent", true, &tasks.urgent.assigned),
        ("urgent", false, &tasks.urgent.unassigned),
        ("regular", true, &tasks.regular.assigned),
        ("regular", false, &tasks.regular.unassigned),
    ];
    for (queue, assigned, list) in buckets {
        if let Some(t) = list.iter().find(|t| t.id.cap == cap && t.id.id == id) {
            return Some((queue, assigned, t));
        }
    }
    None
}

fn confirm(prompt: &str) -> Result<bool> {
    print!("{prompt} [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// Warn on stderr when the server cut any list short, so a short table is
/// never mistaken for the whole queue.
fn warn_if_truncated(tasks: &TasksOverview) {
    let meta = &tasks.meta;
    if !meta.truncated {
        return;
    }
    let t = &meta.totals;
    let advice = if meta.limit < TaskQuery::MAX {
        format!(
            "raise --limit (max {}) or narrow with --status active|terminal",
            TaskQuery::MAX
        )
    } else {
        "already at the server maximum — narrow with --status active|terminal".to_string()
    };
    eprintln!(
        "{} lists capped at {} per group — server has urgent {}/{} assigned/queued, \
         regular {}/{} assigned/queued; {advice}.",
        "note:".yellow().bold(),
        meta.limit,
        t.urgent_assigned,
        t.urgent_unassigned,
        t.regular_assigned,
        t.regular_unassigned,
    );
}

pub fn list(
    unassigned_only: bool,
    cap: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
    all: bool,
) -> Result<()> {
    let cfg = Config::load()?;
    let (server, key) = cfg.require()?;
    let client = Client::new(&server, &key)?;
    let query = if all {
        TaskQuery::everything()
    } else {
        TaskQuery {
            status: status.as_deref().map(|s| match s {
                "active" => "active",
                "terminal" => "terminal",
                _ => "all",
            }),
            limit,
        }
    };
    let tasks = client.list_tasks(query)?;
    let agents = client.list_agents(false)?;
    output::print_tasks_table(&tasks, &agents, unassigned_only, cap.as_deref());
    warn_if_truncated(&tasks);
    Ok(())
}

pub fn describe(cap: &str, id: &str) -> Result<()> {
    let cfg = Config::load()?;
    let (server, key) = cfg.require()?;
    let client = Client::new(&server, &key)?;
    let tasks = client.list_tasks(TaskQuery::everything())?;
    let agents = client.list_agents(false)?;

    let (queue, assigned, task) = find_task(&tasks, cap, id).ok_or_else(|| {
        let hint = if tasks.meta.truncated {
            " — the server list is capped, so an older task may be beyond the newest 1000"
        } else {
            ""
        };
        anyhow::anyhow!(
            "no task found with capability {cap:?} and id {id:?} — it may already be \
             archived/expired, or never existed{hint}"
        )
    })?;
    output::print_task_detail(queue, assigned, task, &agents);
    Ok(())
}

pub fn cancel(cap: &str, id: &str, yes: bool) -> Result<()> {
    let cfg = Config::load()?;
    let (server, key) = cfg.require()?;
    let client = Client::new(&server, &key)?;

    if !yes && !confirm(&format!("Cancel task {cap}[{id}]?"))? {
        println!("Aborted.");
        return Ok(());
    }

    let raw = client.cancel_task(cap, id)?;
    let status = raw
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let message = raw.get("message").and_then(|v| v.as_str()).unwrap_or("");
    println!(
        "{} {cap}[{id}] → {} {message}",
        "OK".green().bold(),
        status.yellow()
    );
    Ok(())
}

pub fn priority(cap: &str, id: &str, priority_raw: &str) -> Result<()> {
    let priority = parse_priority(priority_raw)?;
    let cfg = Config::load()?;
    let (server, key) = cfg.require()?;
    let client = Client::new(&server, &key)?;

    let raw = client.set_task_priority(cap, id, priority)?;
    let prev = raw
        .get("previousPriority")
        .and_then(|v| v.as_u64())
        .and_then(|v| u8::try_from(v).ok());
    let next = raw
        .get("priority")
        .and_then(|v| v.as_u64())
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(priority);
    let message = raw.get("message").and_then(|v| v.as_str()).unwrap_or("");

    let transition = match prev {
        Some(prev) => format!(
            "{} ({prev}) → {} ({next})",
            output::priority_label(prev),
            output::priority_label(next).cyan()
        ),
        None => format!("→ {} ({next})", output::priority_label(next).cyan()),
    };
    println!(
        "{} {cap}[{id}] priority {transition} — {message}",
        "OK".green().bold()
    );
    Ok(())
}

pub fn reset(yes: bool) -> Result<()> {
    let cfg = Config::load()?;
    let (server, key) = cfg.require()?;
    let client = Client::new(&server, &key)?;

    if !yes {
        println!(
            "{}",
            "This permanently clears EVERY task — urgent and regular, queued and running.".red()
        );
        if !confirm("Continue?")? {
            println!("Aborted.");
            return Ok(());
        }
    }

    client.reset_tasks()?;
    println!("{} all tasks reset", "OK".green().bold());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_priority;

    #[test]
    fn parses_numeric_and_named_priorities() {
        assert_eq!(parse_priority("0").unwrap(), 0);
        assert_eq!(parse_priority("low").unwrap(), 0);
        assert_eq!(parse_priority("LOW").unwrap(), 0);
        assert_eq!(parse_priority("1").unwrap(), 1);
        assert_eq!(parse_priority("regular").unwrap(), 1);
        assert_eq!(parse_priority("2").unwrap(), 2);
        assert_eq!(parse_priority("High").unwrap(), 2);
        assert_eq!(parse_priority("3").unwrap(), 3);
        assert_eq!(parse_priority(" critical ").unwrap(), 3);

        assert!(parse_priority("4").is_err());
        assert!(parse_priority("-1").is_err());
        assert!(parse_priority("urgent").is_err());
        assert!(parse_priority("").is_err());
    }
}
