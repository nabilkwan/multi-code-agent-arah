use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use super::{DAY, Limit, LimitKind};

pub const ARGS: &[&str] = &["--output-format", "json", "-p", "/usage"];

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
