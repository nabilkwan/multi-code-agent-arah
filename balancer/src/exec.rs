use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// How long output may stay open after the command itself has ended.
const DRAIN: Duration = Duration::from_secs(1);

/// Runs a command without input and returns its stdout. On timeout, kills it and its children.
pub fn run(mut command: Command, timeout: Duration) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot start {name}"))?;

    let mut stdout = child.stdout.take().context("no stdout")?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.read_to_end(&mut bytes).map(|_| bytes);
        let _ = sender.send(result);
    });

    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            bail!("{name} timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        bail!("{name} failed ({status})");
    }
    let Ok(bytes) = receiver.recv_timeout(DRAIN) else {
        kill_group(child.id());
        bail!("{name} left a process running");
    };
    let bytes = bytes?;
    String::from_utf8(bytes).with_context(|| format!("{name} printed invalid text"))
}

fn kill_group(id: u32) {
    let group = format!("-{id}");
    let _ = Command::new("kill")
        .args(["-KILL", "--", &group])
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str, ms: u64) -> Result<String> {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        run(command, Duration::from_millis(ms))
    }

    #[test]
    fn returns_output_or_fails() {
        assert_eq!(sh("printf hi", 5000).unwrap(), "hi");
        assert!(sh("exit 3", 5000).is_err());
        assert!(run(Command::new("no-such-program"), Duration::from_secs(1)).is_err());
    }

    #[test]
    fn stops_a_stuck_command() {
        let start = Instant::now();
        assert!(sh("sleep 30 & sleep 30", 200).is_err());
        let left = sh("sleep 30 & echo $$; exit 0", 60_000).unwrap_err();
        assert!(left.to_string().contains("left a process running"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
