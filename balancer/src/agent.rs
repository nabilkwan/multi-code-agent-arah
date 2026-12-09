use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use crate::config::{Agent, ReaderKind};
use crate::sandbox::{Access, Login, Sandbox, Tool, find_binary};
use crate::text;

/// Linux refuses program arguments a little longer than this.
const MAX_PROMPT: usize = 120_000;

/// Antigravity quits when it wants something nobody is there to allow.
const READ_PERMISSIONS: &str = r#"{"permissions":{"allow":["command(cat)","command(grep)","command(head)","command(ls)","command(tail)","command(wc)","read_file(/work)"]}}"#;
const READ_ADVICE: &str = "Use your file tools instead of shell commands. The only commands that \
                           work here are cat, grep, head, ls, tail and wc.\n";

pub struct Request<'a> {
    pub name: &'a str,
    pub agent: &'a Agent,
    pub prompt: &'a str,
    /// The folder the agent sees.
    pub tree: &'a Path,
    pub access: Access,
    pub tools: &'a [Tool],
    pub timeout: Duration,
}

/// Gives an agent a prompt inside the sandbox and returns what it printed.
pub fn ask(request: &Request) -> Result<String> {
    let Request { name, agent, .. } = *request;
    let mut prompt = request.prompt.to_string();
    if agent.reader == ReaderKind::Antigravity {
        prompt += READ_ADVICE;
    }
    ensure!(prompt.len() <= MAX_PROMPT, "the prompt is too long");
    let binary = find_binary(agent.binary.as_deref().unwrap_or(name))?;
    let file = binary
        .file_name()
        .and_then(|f| f.to_str())
        .context("bad agent path")?;
    let sandbox = Sandbox {
        tree: request.tree,
        access: request.access,
        tools: request.tools,
        login: Some(Login {
            kind: agent.reader,
            binary: &binary,
        }),
    };
    // Some agents only say on stderr why they gave no answer.
    let mut program = vec!["sh", "-c", r#"exec "$@" 2>&1"#, "sh", file];
    program.extend(arguments(agent, request.access));
    if agent.reader == ReaderKind::Kiro {
        program.push(&prompt);
    } else {
        program.extend(["-p", &prompt]);
    }
    let output = sandbox.run(&program, request.timeout)?.output;
    let answer = text::clean(&String::from_utf8_lossy(&output.stdout));
    ensure!(
        output.success,
        "{name} stopped with an error: {}",
        text::tail(answer.trim(), 500)
    );
    Ok(answer)
}

/// The sandbox sets the real limits; these keep the agents from asking for permission.
fn arguments(agent: &Agent, access: Access) -> Vec<&str> {
    let write = access == Access::Writable;
    let mut args = match agent.reader {
        ReaderKind::Claude => vec![
            "--no-session-persistence",
            "--permission-mode",
            "acceptEdits",
            "--allowedTools",
            if write {
                "Read,Glob,Grep,Edit,Write,Bash"
            } else {
                "Read,Glob,Grep"
            },
        ],
        ReaderKind::Antigravity => {
            vec!["--mode", "accept-edits", "--settings", READ_PERMISSIONS]
        }
        ReaderKind::Kiro => vec![
            "chat",
            "--no-interactive",
            if write {
                "--trust-tools=fs_read,fs_write,grep,glob,execute_bash"
            } else {
                "--trust-tools=fs_read,grep,glob"
            },
        ],
    };
    if let Some(model) = &agent.model {
        args.extend(["--model", model]);
    }
    args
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
}
