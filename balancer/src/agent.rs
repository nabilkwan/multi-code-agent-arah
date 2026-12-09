use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use crate::agents;
use crate::config::Agent;
use crate::sandbox::{Access, Login, Sandbox, Tool, find_binary};
use crate::text;

/// Linux refuses program arguments a little longer than this.
const MAX_PROMPT: usize = 120_000;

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
    let cli = agents::of(agent.reader);
    let args = cli.ask(request.prompt, request.access, agent.model.as_deref());
    ensure!(
        args.iter().all(|a| a.len() <= MAX_PROMPT),
        "the prompt is too long"
    );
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
    program.extend(args.iter().map(String::as_str));
    let output = sandbox.run(&program, request.timeout)?.output;
    let answer = text::clean(&String::from_utf8_lossy(&output.stdout));
    ensure!(
        output.success,
        "{name} stopped with an error: {}",
        text::tail(answer.trim(), 500)
    );
    Ok(answer)
}
