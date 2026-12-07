use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// How long output may stay open after the command itself has ended.
const DRAIN: Duration = Duration::from_secs(1);

/// More than this is cut off, so a runaway program cannot fill the memory.
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;

pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub truncated: bool,
}

/// Runs a command that must succeed and returns its stdout.
pub fn run(command: Command, timeout: Duration) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = output(command, timeout)?;
    if !output.success {
        bail!("{name} failed");
    }
    String::from_utf8(output.stdout).with_context(|| format!("{name} printed invalid text"))
}

/// Runs a command without input. On timeout, kills it and its children.
pub fn output(mut command: Command, timeout: Duration) -> Result<Output> {
    let name = command.get_program().to_string_lossy().into_owned();
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot start {name}"))?;

    let stdout = child.stdout.take().context("no stdout")?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(MAX_OUTPUT)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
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
    let Ok(bytes) = receiver.recv_timeout(DRAIN) else {
        kill_group(child.id());
        bail!("{name} left a process running");
    };
    let stdout = bytes?;
    Ok(Output {
        success: status.success(),
        truncated: stdout.len() as u64 >= MAX_OUTPUT,
        stdout,
    })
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
