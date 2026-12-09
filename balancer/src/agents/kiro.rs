use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan};

use super::{Cli, USAGE_TIMEOUT, with_model};
use crate::config::Agent;
use crate::exec;
use crate::sandbox::Access;
use crate::usage::{DAY, Limit, LimitKind, Reading};

const READY: &str = "ask a question or describe a task";
const TRUST: &str = "Trust this workspace?";
const DEFAULT_BONUS_WINDOW: i64 = 30 * DAY;

pub struct Kiro;

impl Cli for Kiro {
    fn ask(&self, prompt: &str, access: Access, model: Option<&str>) -> Vec<String> {
        let tools = match access {
            Access::Writable => "--trust-tools=fs_read,fs_write,grep,glob,execute_bash",
            Access::ReadOnly => "--trust-tools=fs_read,grep,glob",
        };
        let args = vec!["chat".into(), "--no-interactive".into(), tools.into()];
        let mut args = with_model(args, model);
        args.push(prompt.into());
        args
    }

    fn probe(&self) -> &'static [&'static str] {
        &["chat", "--list-models"]
    }

    fn usage(&self, binary: &str, workspace: &Path, agent: &Agent) -> Result<Reading> {
        let screen = read_screen(binary, workspace, USAGE_TIMEOUT)?;
        let taken_at = Timestamp::now();
        let limits = parse(&screen, agent.bonus_start, taken_at)?;
        Ok(Reading { taken_at, limits })
    }
}

/// Kiro only shows usage on its interactive screen, so this opens one in a private tmux server.
pub fn read_screen(binary: &str, workspace: &Path, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let tmux = Tmux::start(binary, workspace)?;
    tmux.wait(deadline, "Kiro's prompt", |s| s.contains(READY))
        .with_context(|| format!("in {}", workspace.display()))?;
    tmux.run(&["send-keys", "-l", "/usage"])?;
    // Checked before Enter, so nothing else can be sent to the model.
    tmux.wait(deadline, "the typed command", |s| {
        !s.contains(READY) && s.contains("/usage")
    })?;
    tmux.run(&["send-keys", "Enter"])?;
    tmux.wait(deadline, "the usage screen", |s| {
        s.contains("Estimated Usage") && s.contains("Credits (")
    })?;
    // The bonus section can be drawn slightly later.
    sleep(Duration::from_secs(1));
    tmux.run(&["capture-pane", "-p"])
}

struct Tmux {
    socket: String,
    workspace: PathBuf,
}

impl Tmux {
    fn start(binary: &str, workspace: &Path) -> Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let tmux = Self {
            socket: format!("balancer-{}-{count}", std::process::id()),
            workspace: workspace.to_path_buf(),
        };
        let dir = workspace.to_str().context("workspace path is not UTF-8")?;
        tmux.run(&[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-x",
            "140",
            "-y",
            "50",
            "-c",
            dir,
            "--",
            binary,
            "chat",
            "--trust-tools=",
        ])?;
        Ok(tmux)
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let mut command = Command::new("tmux");
        command.arg("-L").arg(&self.socket).args(args);
        exec::run(command, Duration::from_secs(10))
    }

    fn wait(&self, deadline: Instant, what: &str, ready: impl Fn(&str) -> bool) -> Result<()> {
        loop {
            let screen = self
                .run(&["capture-pane", "-p"])
                .context("Kiro closed early")?;
            if screen.contains(TRUST) {
                bail!(
                    "Kiro asks to trust the balancer's empty folder. Run this once and accept: cd {} && kiro-cli chat",
                    self.workspace.display()
                );
            }
            if ready(&screen) {
                return Ok(());
            }
            ensure!(Instant::now() < deadline, "timed out waiting for {what}");
            sleep(Duration::from_millis(250));
        }
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = self.run(&["kill-server"]);
    }
}

pub fn parse(screen: &str, bonus_start: Option<Date>, now: Timestamp) -> Result<Vec<Limit>> {
    let lines = || screen.lines().map(str::trim);
    let reset = lines()
        .find_map(|l| l.strip_prefix("Estimated Usage"))
        .and_then(|l| l.split_once("resets on "))
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .context("no reset date")?;
    let reset: Date = reset.parse().context("cannot read the reset date")?;
    let midnight = |d: Date| -> Result<Timestamp> { Ok(d.to_zoned(TimeZone::UTC)?.timestamp()) };
    let resets_at = midnight(reset)?;
    let started = midnight(reset.checked_sub(1.month())?)?;

    let plan = lines()
        .find_map(|l| l.strip_prefix("Credits ("))
        .and_then(|l| l.split_once(" covered in plan"))
        .and_then(|(credits, _)| credits.split_once(" of "))
        .context("no plan credits")?;
    let (remaining, capacity) = credits(plan.0, plan.1)?;
    let mut limits = vec![Limit {
        name: "plan".into(),
        kind: LimitKind::Pool,
        remaining,
        capacity,
        resets_at,
        window_seconds: resets_at.as_second() - started.as_second(),
    }];

    let bonus = lines()
        .skip_while(|l| *l != "Bonus credits")
        .filter_map(|l| l.split_once(" credits used, expires in "));
    for (left, expiry) in bonus {
        let (_, amounts) = left
            .rsplit_once(": ")
            .context("cannot read bonus credits")?;
        let (used, total) = amounts
            .split_once('/')
            .context("cannot read bonus credits")?;
        let (remaining, capacity) = credits(used, total)?;
        let days: i64 = expiry
            .split_whitespace()
            .next()
            .context("no bonus expiry")?
            .parse()
            .context("cannot read the bonus expiry")?;
        ensure!((0..=3650).contains(&days), "bonus expiry is out of range");
        // "0 days" still has part of today left.
        let resets_at = now + SignedDuration::from_secs(days.max(1) * DAY);
        let window_seconds = match bonus_start {
            Some(date) => resets_at.as_second() - midnight(date)?.as_second(),
            None => DEFAULT_BONUS_WINDOW,
        };
        ensure!(window_seconds > 0, "bonus_start is after the bonus expires");
        limits.push(Limit {
            name: "bonus".into(),
            kind: LimitKind::Pool,
            remaining,
            capacity,
            resets_at,
            window_seconds,
        });
    }
    Ok(limits)
}

/// Remaining fraction and total.
fn credits(used: &str, total: &str) -> Result<(f64, f64)> {
    let number = |s: &str| -> Result<f64> {
        let value: f64 = s.trim().replace(',', "").parse()?;
        ensure!(value.is_finite() && value >= 0.0, "bad credit amount {s:?}");
        Ok(value)
    };
    let (used, total) = (number(used)?, number(total)?);
    ensure!(total > 0.0, "credit total is zero");
    Ok(((1.0 - used / total).max(0.0), total))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: &str = "
 /usage
 Estimated Usage | resets on 2027-01-01 | KIRO STUDENT
 Credits (0.00 of 1000 covered in plan)
 ████████████ 0.0%
 Bonus credits
 Example-Bonus: 256.38/1000 credits used, expires in 24 days
 esc to close                      Tab to switch to /context
";

    fn now() -> Timestamp {
        "2026-12-07T03:00:00Z".parse().unwrap()
    }

    #[test]
    fn reads_sample() {
        let limits = parse(SCREEN, None, now()).unwrap();
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].remaining, 1.0);
        assert_eq!(limits[0].window_seconds, 31 * DAY);
        assert!((limits[1].remaining - 0.74362).abs() < 1e-9);
        assert_eq!(limits[1].resets_at.to_string(), "2026-12-31T03:00:00Z");
        assert_eq!(limits[1].window_seconds, 30 * DAY);
    }

    #[test]
    fn bonus_start_sets_the_window() {
        let start = jiff::civil::date(2026, 11, 21);
        let limits = parse(SCREEN, Some(start), now()).unwrap();
        assert_eq!(limits[1].window_seconds, 40 * DAY + 3 * 3600);
    }

    #[test]
    fn works_without_a_bonus() {
        let (plan_only, _) = SCREEN.split_once(" Bonus credits").unwrap();
        assert_eq!(parse(plan_only, None, now()).unwrap().len(), 1);
    }

    #[test]
    fn overuse_counts_as_empty() {
        let over = SCREEN.replace("0.00 of 1000", "1,200.50 of 1,000");
        assert_eq!(parse(&over, None, now()).unwrap()[0].remaining, 0.0);
    }

    #[test]
    fn rejects_surprises() {
        for (from, to) in [
            ("2027-01-01", "soon"),
            ("0.00 of 1000", "some of 1000"),
            ("0.00 of 1000", "0 of 0"),
            ("256.38/1000", "256.38"),
            ("24 days", "x days"),
            ("Estimated Usage", "Usage"),
        ] {
            assert!(
                parse(&SCREEN.replace(from, to), None, now()).is_err(),
                "{to}"
            );
        }
    }
}
