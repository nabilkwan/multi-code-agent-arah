use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use super::{Cli, output, with_model};
use crate::config::Agent;
use crate::sandbox::Access;
use crate::usage::{DAY, Limit, LimitKind, Reading};

pub const ARGS: &[&str] = &["--output-format", "json", "-p", "/usage"];

/// Antigravity quits when it wants something nobody is there to allow.
const READ_PERMISSIONS: &str = r#"{"permissions":{"allow":["command(cat)","command(grep)","command(head)","command(ls)","command(tail)","command(wc)","read_file(/work)"]}}"#;
const READ_ADVICE: &str = "Use your file tools instead of shell commands. The only commands that \
                           work here are cat, grep, head, ls, tail and wc.\n";

pub struct Antigravity;

impl Cli for Antigravity {
    fn ask(&self, prompt: &str, _: Access, model: Option<&str>) -> Vec<String> {
        let args = ["--mode", "accept-edits", "--settings", READ_PERMISSIONS];
        let mut args = with_model(args.map(String::from).to_vec(), model);
        args.extend(["-p".into(), format!("{prompt}{READ_ADVICE}")]);
        args
    }

    fn probe(&self) -> &'static [&'static str] {
        ARGS
    }

    fn usage(&self, binary: &str, workspace: &Path, _: &Agent) -> Result<Reading> {
        let text = output(binary, workspace, ARGS)?;
        let limits = parse(&text)?;
        Ok(Reading {
            taken_at: jiff::Timestamp::now(),
            limits,
        })
    }
}

#[derive(Deserialize)]
struct Output {
    num_turns: u32,
    command: Option<Command>,
}
#[derive(Deserialize)]
struct Command {
    data: Data,
}
#[derive(Deserialize)]
struct Data {
    groups: Vec<Group>,
}
#[derive(Deserialize)]
struct Group {
    name: String,
    buckets: Vec<Bucket>,
}
#[derive(Deserialize)]
struct Bucket {
    window: String,
    remaining_fraction: f64,
    reset_time: jiff::Timestamp,
}

pub fn parse(text: &str) -> Result<Vec<Limit>> {
    let output: Output = serde_json::from_str(text).context("unexpected usage output")?;
    ensure!(output.num_turns == 0, "/usage was sent to the model");
    let groups = output.command.context("no usage data")?.data.groups;
    let mut limits = Vec::new();
    for group in groups {
        for bucket in group.buckets {
            let window_seconds = match bucket.window.as_str() {
                "weekly" => 7 * DAY,
                "daily" => DAY,
                other => bail!("unknown limit window {other:?}"),
            };
            ensure!(
                (0.0..=1.0).contains(&bucket.remaining_fraction),
                "remaining usage is out of range"
            );
            limits.push(Limit {
                name: format!("{} {}", group.name, bucket.window),
                kind: LimitKind::Shared,
                remaining: bucket.remaining_fraction,
                capacity: 1.0,
                resets_at: bucket.reset_time,
                window_seconds,
            });
        }
    }
    ensure!(!limits.is_empty(), "no usage limits found");
    Ok(limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::WORK;

    #[test]
    fn antigravity_may_read_files_only_in_the_project() {
        let settings: serde_json::Value = serde_json::from_str(READ_PERMISSIONS).unwrap();
        let allowed = settings["permissions"]["allow"].as_array().unwrap();
        let reads: Vec<_> = allowed
            .iter()
            .filter_map(|rule| rule.as_str())
            .filter(|rule| rule.starts_with("read_file"))
            .collect();
        assert_eq!(reads, [format!("read_file({WORK})")]);
    }

    const SAMPLE: &str = r#"{"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.75,"reset_time":"2026-12-14T02:36:40Z"}]}]}}}"#;

    #[test]
    fn reads_sample() {
        let limits = parse(SAMPLE).unwrap();
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].remaining, 0.75);
        assert_eq!(limits[0].resets_at.to_string(), "2026-12-14T02:36:40Z");
        assert_eq!(limits[0].window_seconds, 7 * DAY);
    }

    #[test]
    fn rejects_surprises() {
        for (from, to) in [
            ("\"num_turns\":0", "\"num_turns\":1"),
            ("\"weekly\"", "\"lunar\""),
            ("0.75", "75"),
            ("remaining_fraction", "renamed"),
        ] {
            assert!(parse(&SAMPLE.replace(from, to)).is_err(), "{to}");
        }
        assert!(parse("").is_err());
    }
}
