//! What the pull request and its commit say.

use std::fmt::Write;

use crate::record::{Person, RunRecord, TaskRecord};

/// Text from a run, made safe for a pull request: on one line, without anything GitHub would
/// turn into a link, a mention or a table column.
fn quote(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| *c != '`')
        .collect();
    format!("`{}`", flat.trim().replace('|', "¦"))
}

fn person(p: &Person, role: &str) -> String {
    let family = p.family.as_deref().unwrap_or("unknown family");
    format!("{} ({family}, {}{role})", quote(&p.name), p.level)
}

fn times(n: usize) -> String {
    if n == 1 {
        "1 time".into()
    } else {
        format!("{n} times")
    }
}

fn name(task: &TaskRecord) -> String {
    match &task.id {
        Some(id) => format!("{} {}", quote(id), quote(&task.title)),
        None => quote(&task.title),
    }
}

pub fn title(record: &RunRecord) -> String {
    let titles: Vec<&str> = record.landed().map(|(t, _)| t.title.as_str()).collect();
    let first: String = titles
        .first()
        .copied()
        .unwrap_or("Agent work")
        .chars()
        .take(80)
        .collect();
    let first = first.replace(['\n', '\r'], " ");
    match titles.len() {
        0 | 1 => first,
        n => format!("{first} and {} more", n - 1),
    }
}

pub fn commit_message(record: &RunRecord, run: &str) -> String {
    let mut text = format!(
        "{}\n\nApproved work from balancer run {run}.\n\n",
        title(record)
    );
    for (task, landed) in record.landed() {
        let author = task.author.as_ref().map_or("?", |a| a.name.as_str());
        let mut by: Vec<&str> = landed.approved_by.iter().map(|p| p.name.as_str()).collect();
        by.extend(landed.overruled.iter().map(|o| o.judge.name.as_str()));
        let _ = writeln!(
            text,
            "- {}: by {author}, approved by {}",
            task.title,
            by.join(", ")
        );
    }
    text
}

pub fn body(record: &RunRecord, run: &str) -> String {
    let mut text = String::from(
        "Opened by the integrator with exactly the files a balancer run approved. Nothing was \
         changed after approval.\n\n| Task | Author | Approved by | Result |\n|---|---|---|---|\n",
    );
    for task in &record.tasks {
        let author = task.author.as_ref().map_or("—".into(), |a| person(a, ""));
        let (by, result) = match (&task.approval, &task.stopped) {
            (Some(landed), _) => {
                let mut by: Vec<String> =
                    landed.approved_by.iter().map(|p| person(p, "")).collect();
                by.extend(landed.overruled.iter().map(|o| person(&o.judge, ", judge")));
                (by.join(", "), format!("landed, {} risk", landed.risk))
            }
            (None, Some(why)) => ("—".into(), format!("stopped: {}", quote(why))),
            (None, None) => ("—".into(), "not finished".into()),
        };
        let _ = writeln!(text, "| {} | {author} | {by} | {result} |", name(task));
    }

    let mut section = |heading: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            let _ = write!(text, "\n### {heading}\n\n");
            for line in lines {
                let _ = writeln!(text, "- {line}");
            }
        }
    };
    let landed = || record.landed();
    section(
        "Look closely at",
        landed()
            .flat_map(|(t, l)| {
                l.concerns
                    .iter()
                    .map(move |c| format!("{}: {}", name(t), quote(c)))
            })
            .collect(),
    );
    section(
        "Rejections set aside by a judge",
        landed()
            .flat_map(|(t, l)| {
                l.overruled.iter().map(move |o| {
                    format!(
                        "{}: {} rejected it; {} sided with the author",
                        name(t),
                        quote(&o.reviewer),
                        quote(&o.judge.name)
                    )
                })
            })
            .collect(),
    );
    section(
        "Sent back before approval",
        landed()
            .filter_map(|(t, _)| {
                let count = |kind: &str| t.history.iter().filter(|e| e.event == kind).count();
                let (rejected, failed) = (count("rejected"), count("not_accepted"));
                (rejected + failed > 0).then(|| {
                    format!(
                        "{}: rejected {}, failed the checks {}",
                        name(t),
                        times(rejected),
                        times(failed)
                    )
                })
            })
            .collect(),
    );
    let content = record.content.as_deref().unwrap_or("none");
    let _ = write!(
        text,
        "\nRun {}, started from {}, files {}.\n",
        quote(run),
        quote(&record.base),
        quote(content)
    );
    text
}
