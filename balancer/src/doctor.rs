use std::net::TcpListener;
use std::time::Duration;

use anyhow::{Result, ensure};

use crate::config::{Agent, ReaderKind};
use crate::sandbox::{Access, Login, Sandbox, find_binary};
use crate::temp::TempDir;
use crate::text;
use crate::usage::{antigravity, claude};

const TIMEOUT: Duration = Duration::from_secs(90);

/// Each line prints a name when the sandbox fails to stop something.
const PROBE: &str = r#"
[ -e "$1" ] && echo "can see files outside the project"
for p in Fiuu .ssh .aws .gitconfig .netrc .kiro .claude/projects .claude.json .bash_history; do
    [ -e "$HOME/$p" ] && echo "can see ~/$p"
done
for p in /mnt /run /var /home/*/.ssh; do [ -e "$p" ] && echo "can see $p"; done
touch /work/probe 2>/dev/null && echo "can change a read-only project"
touch /usr/probe /probe 2>/dev/null && echo "can change system files"
socat -u OPEN:/dev/null "TCP:127.0.0.1:$2,connect-timeout=2" 2>/dev/null && echo "can reach local services"
socat -u OPEN:/dev/null TCP:1.1.1.1:443,connect-timeout=2 2>/dev/null && echo "can bypass the proxy"
timeout 2 socat VSOCK-LISTEN:50999 - </dev/null 2>&1 | grep -q 'not permitted' || echo "can reach Windows"
printf 'CONNECT example.com:443 HTTP/1.1\r\n\r\n' | timeout 5 socat -t 3 - TCP:127.0.0.1:3128 2>/dev/null | grep -q 403 || echo "proxy does not refuse other sites"
unshare -U true 2>/dev/null && echo "can create namespaces"
echo done
"#;

/// Proves that the sandbox holds and that the agent starts in it. Uses no credits.
pub fn examine(name: &str, agent: &Agent) -> Result<Vec<String>> {
    let binary = find_binary(agent.binary.as_deref().unwrap_or(name))?;
    let temp = TempDir::new()?;
    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree)?;
    let outside = temp.path().join("outside");
    std::fs::write(&outside, "")?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port().to_string();
    let sandbox = || Sandbox {
        tree: &tree,
        access: Access::ReadOnly,
        tools: &[],
        login: Some(Login {
            kind: agent.reader,
            binary: &binary,
        }),
    };

    let outside = outside.display().to_string();
    let probe = sandbox().run(&["sh", "-c", PROBE, "sh", &outside, &port], TIMEOUT)?;
    let text = String::from_utf8_lossy(&probe.output.stdout).into_owned();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    ensure!(
        lines.pop().as_deref() == Some("done"),
        "the sandbox did not start"
    );

    let args: &[&str] = match agent.reader {
        ReaderKind::Antigravity => antigravity::ARGS,
        ReaderKind::Claude => claude::ARGS,
        ReaderKind::Kiro => &["chat", "--list-models"],
    };
    let file = binary.file_name().unwrap_or_default().to_string_lossy();
    let show_errors = ["sh", "-c", r#"exec "$@" 2>&1"#, "sh", &*file];
    let output = sandbox()
        .run(&[&show_errors, args].concat(), TIMEOUT)?
        .output;
    if !output.success {
        let said = text::clean(&String::from_utf8_lossy(&output.stdout));
        let said = text::tail(said.trim(), 200);
        lines.push(format!("the agent does not start in the sandbox: {said}"));
    }
    Ok(lines)
}
