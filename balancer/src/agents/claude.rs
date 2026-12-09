use std::path::Path;

use anyhow::{Context, Result, ensure};
use jiff::civil::{Date, DateTime};
use jiff::{SignedDuration, Timestamp, ToSpan};
use serde::Deserialize;

use super::{Cli, output, with_model};
use crate::config::Agent;
use crate::sandbox::Access;
use crate::usage::{DAY, Limit, LimitKind, Reading};

pub const ARGS: &[&str] = &["-p", "/usage", "--output-format", "json"];

pub struct Claude;

impl Cli for Claude {
    fn ask(&self, prompt: &str, access: Access, model: Option<&str>) -> Vec<String> {
        let tools = match access {
            Access::Writable => "Read,Glob,Grep,Edit,Write,Bash",
            Access::ReadOnly => "Read,Glob,Grep",
        };
        let args = [
            "--no-session-persistence",
            "--permission-mode",
            "acceptEdits",
        ];
        let mut args: Vec<String> = args.map(String::from).to_vec();
        args.extend(["--allowedTools".into(), tools.into()]);
        let mut args = with_model(args, model);
        args.extend(["-p".into(), prompt.into()]);
        args
    }

    fn probe(&self) -> &'static [&'static str] {
        ARGS
    }

    fn usage(&self, binary: &str, workspace: &Path, _: &Agent) -> Result<Reading> {
        let text = output(binary, workspace, ARGS)?;
        let taken_at = Timestamp::now();
        let limits = parse(&text, taken_at)?;
        Ok(Reading { taken_at, limits })
    }
}

const WINDOWS: [(&str, &str, i64); 2] = [
    ("Current session: ", "session", 5 * 3600),
    ("Current week (all models): ", "week", 7 * DAY),
];

#[derive(Deserialize)]
struct Output {
    is_error: bool,
    num_turns: u32,
    result: String,
}

pub fn parse(text: &str, now: Timestamp) -> Result<Vec<Limit>> {
    let output: Output = serde_json::from_str(text).context("unexpected usage output")?;
    ensure!(output.num_turns == 0, "/usage was sent to the model");
    ensure!(!output.is_error, "the usage command failed");
    WINDOWS
        .iter()
        .map(|(prefix, name, window)| {
            let line = output
                .result
                .lines()
                .find_map(|l| l.trim().strip_prefix(prefix))
                .with_context(|| format!("no {name} limit found"))?;
            parse_line(line, name, *window, now).with_context(|| format!("cannot read {line:?}"))
        })
        .collect()
}

/// Reads `4% used · resets Dec 7, 1:40pm (Asia/Kuala_Lumpur)`.
fn parse_line(line: &str, name: &str, window: i64, now: Timestamp) -> Result<Limit> {
    let (used, rest) = line.split_once("% used").context("no percentage")?;
    let used: f64 = used.trim().parse()?;
    ensure!((0.0..=100.0).contains(&used), "percentage is out of range");
    let resets_at = match rest.split_once("resets ") {
        Some((_, when)) => parse_reset(when.trim(), now)?,
        // A window only starts once something is used.
        None if used == 0.0 => now + SignedDuration::from_secs(window),
        None => anyhow::bail!("no reset time"),
    };
    Ok(Limit {
        name: name.to_string(),
        kind: LimitKind::Shared,
        remaining: 1.0 - used / 100.0,
        capacity: 1.0,
        resets_at,
        window_seconds: window,
    })
}

fn parse_reset(text: &str, now: Timestamp) -> Result<Timestamp> {
    let (when, zone) = text.split_once(" (").context("no time zone")?;
    let zone = zone.trim_end().trim_end_matches(')');
    let (day, time) = when.split_once(", ").context("no time")?;
    let format = if time.contains(':') {
        "%I:%M%p"
    } else {
        "%I%p"
    };
    let time = jiff::civil::Time::strptime(format, time)?;
    let local_year = now.in_tz(zone)?.year();
    let date = Date::strptime("%Y %b %d", format!("{local_year} {day}"))?;
    let at = |d: Date| -> Result<Timestamp> {
        Ok(DateTime::from_parts(d, time).in_tz(zone)?.timestamp())
    };
    // The year is not shown, so a date well in the past belongs to next year.
    let reset = at(date)?;
    if reset < now - SignedDuration::from_secs(DAY) {
        return at(date.checked_add(1.year())?);
    }
    Ok(reset)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULT: &str = "You are using your subscription\\n\\nCurrent session: 4% used · resets Dec 7, 1:40pm (Asia/Kuala_Lumpur)\\nCurrent week (all models): 30% used · resets Dec 13, 1am (Asia/Kuala_Lumpur)\\n\\n  58%  See what fills your context";

    fn sample() -> String {
        format!(r#"{{"is_error":false,"num_turns":0,"result":"{RESULT}"}}"#)
    }
    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn reads_sample() {
        let limits = parse(&sample(), at("2026-12-07T03:00:00Z")).unwrap();
        assert_eq!(limits.len(), 2);
        assert!((limits[0].remaining - 0.96).abs() < 1e-9);
        assert_eq!(limits[0].resets_at, at("2026-12-07T05:40:00Z"));
        assert!((limits[1].remaining - 0.7).abs() < 1e-9);
        assert_eq!(limits[1].resets_at, at("2026-12-12T17:00:00Z"));
    }

    #[test]
    fn reset_can_fall_in_next_year() {
        let reset = parse_reset("Jan 2, 12am (UTC)", at("2026-12-30T00:00:00Z")).unwrap();
        assert_eq!(reset, at("2027-01-02T00:00:00Z"));
    }

    #[test]
    fn unused_session_has_no_reset() {
        let now = at("2026-12-07T03:00:00Z");
        let text = sample().replace(
            "4% used · resets Dec 7, 1:40pm (Asia/Kuala_Lumpur)",
            "0% used",
        );
        let limits = parse(&text, now).unwrap();
        assert_eq!(limits[0].resets_at, at("2026-12-07T08:00:00Z"));
    }

    #[test]
    fn rejects_surprises() {
        let now = at("2026-12-07T03:00:00Z");
        for (from, to) in [
            ("\"num_turns\":0", "\"num_turns\":1"),
            ("\"is_error\":false", "\"is_error\":true"),
            ("Current week", "This week"),
            ("4% used", "lots used"),
            ("4% used", "140% used"),
            ("Dec 7", "Someday"),
            ("Asia/Kuala_Lumpur", "Nowhere"),
        ] {
            assert!(parse(&sample().replace(from, to), now).is_err(), "{to}");
        }
    }
}
