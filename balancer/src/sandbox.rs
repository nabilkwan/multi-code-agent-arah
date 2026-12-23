use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::config::ReaderKind;
use crate::exec::{self, Output};
use crate::proxy::Proxy;
use crate::temp::TempDir;

/// Where the project is mounted inside the sandbox.
pub const WORK: &str = "/work";

const PROXY_URL: &str = "http://127.0.0.1:3128";

/// Connects the sandbox's private network to the proxy, then starts the program.
const WITH_PROXY: &str = r#"
socat TCP-LISTEN:3128,bind=127.0.0.1,fork,reuseaddr UNIX-CONNECT:/proxy/socket 2>/dev/null &
for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    socat -u OPEN:/dev/null TCP:127.0.0.1:3128 2>/dev/null && break
    sleep 0.1
done
exec "$@""#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    Writable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Rust,
}

pub struct Login<'a> {
    pub kind: ReaderKind,
    pub binary: &'a Path,
}

/// Hides everything except the system, the project, and what is listed here.
pub struct Sandbox<'a> {
    pub tree: &'a Path,
    pub access: Access,
    pub tools: &'a [Tool],
    /// Adds the agent, its sign-in and its servers. Without it there is no network.
    pub login: Option<Login<'a>>,
}

pub struct Finished {
    pub output: Output,
    pub denied: Vec<String>,
}

impl Sandbox<'_> {
    pub fn run(&self, program: &[&str], timeout: Duration) -> Result<Finished> {
        let temp = TempDir::new()?;
        let filter = temp.path().join("seccomp");
        std::fs::write(&filter, seccomp_filter()?)?;
        let proxy_dir = temp.path().join("proxy");
        std::fs::create_dir(&proxy_dir)?;
        let proxy = match &self.login {
            Some(login) => Some(Proxy::start(&proxy_dir.join("socket"), hosts(login.kind))?),
            None => None,
        };

        let mut command = Command::new("sh");
        command
            .args(["-c", r#"exec 9<"$0"; exec bwrap --seccomp 9 "$@""#])
            .arg(&filter)
            .args(self.mounts(&proxy_dir)?)
            .arg("--");
        if proxy.is_some() {
            command.args(["sh", "-c", WITH_PROXY, "sh"]);
        }
        command.args(program);
        let output = exec::output(command, timeout)?;
        let denied = proxy.map_or_else(Vec::new, |p| p.denied());
        Ok(Finished { output, denied })
    }

    fn mounts(&self, proxy_dir: &Path) -> Result<Vec<OsString>> {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
        ensure!(
            home.is_absolute() && home.components().count() > 2,
            "unexpected HOME {}",
            home.display()
        );
        let mut args: Vec<OsString> = Vec::new();
        let mut add = |items: &[&dyn AsRef<std::ffi::OsStr>]| {
            args.extend(items.iter().map(|i| i.as_ref().to_os_string()));
        };
        add(&[&"--unshare-all", &"--unshare-user", &"--disable-userns"]);
        add(&[&"--die-with-parent", &"--new-session", &"--clearenv"]);
        add(&[&"--cap-drop", &"ALL"]);
        add(&[&"--ro-bind", &"/usr", &"/usr"]);
        for name in ["bin", "sbin", "lib", "lib64"] {
            add(&[&"--symlink", &format!("usr/{name}"), &format!("/{name}")]);
        }
        for name in [
            "alternatives",
            "ca-certificates",
            "ld.so.cache",
            "passwd",
            "ssl",
        ] {
            let path = format!("/etc/{name}");
            add(&[&"--ro-bind-try", &path, &path]);
        }
        add(&[&"--proc", &"/proc", &"--dev", &"/dev"]);
        add(&[&"--size", &"1073741824", &"--tmpfs", &"/tmp"]);
        add(&[&"--size", &"1073741824", &"--tmpfs", &home]);

        let mut path = format!("{}/.local/bin:/usr/bin", home.display());
        for tool in self.tools {
            match tool {
                Tool::Rust => {
                    for part in [".cargo/bin", ".cargo/registry", ".cargo/git", ".rustup"] {
                        let part = home.join(part);
                        add(&[&"--ro-bind-try", &part, &part]);
                    }
                    path = format!("{}/.cargo/bin:{path}", home.display());
                    add(&[&"--setenv", &"CARGO_NET_OFFLINE", &"true"]);
                }
            }
        }
        if let Some(login) = &self.login {
            let real = login.binary.canonicalize()?;
            let name = login.binary.file_name().context("bad agent path")?;
            add(&[&"--ro-bind", &real, &home.join(".local/bin").join(name)]);
            for file in login_files(login.kind) {
                let file = home.join(file);
                add(&[&"--ro-bind", &file, &file]);
            }
            add(&[&"--ro-bind", &proxy_dir, &"/proxy"]);
            for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
                add(&[&"--setenv", &key, &PROXY_URL]);
            }
            add(&[&"--setenv", &"DISABLE_AUTOUPDATER", &"1"]);
        }
        for (key, value) in [
            ("PATH", path.as_str()),
            ("TERM", "xterm-256color"),
            ("LANG", "C.UTF-8"),
        ] {
            add(&[&"--setenv", &key, &value]);
        }
        add(&[&"--setenv", &"HOME", &home]);
        let bind = match self.access {
            Access::ReadOnly => "--ro-bind",
            Access::Writable => "--bind",
        };
        add(&[&bind, &self.tree, &WORK, &"--chdir", &WORK]);
        // Last, so that nothing new can be created outside the mounts above.
        add(&[&"--remount-ro", &"/"]);
        Ok(args)
    }
}

/// Sign-in files only. The folders around them hold past conversations, so they stay hidden.
fn login_files(kind: ReaderKind) -> &'static [&'static str] {
    match kind {
        ReaderKind::Claude => &[".claude/.credentials.json"],
        ReaderKind::Antigravity => &[".gemini/antigravity-cli/antigravity-oauth-token"],
        // Since 3.10.1 Kiro's program files are in runtime/<version>, renamed by every update.
        ReaderKind::Kiro => &[
            ".local/share/kiro-cli/data.sqlite3",
            ".local/share/kiro-cli/runtime",
        ],
    }
}

/// Claude's and Kiro's sign-in servers are left out on purpose: a sign-in renewed in here could
/// not be saved, which may sign the user out. Reading usage outside the sandbox renews it.
fn hosts(kind: ReaderKind) -> &'static [&'static str] {
    match kind {
        ReaderKind::Claude => &["api.anthropic.com"],
        ReaderKind::Antigravity => &[
            "aicode.googleapis.com",
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
            "oauth2.googleapis.com",
            "www.googleapis.com",
        ],
        ReaderKind::Kiro => &[
            "management.us-east-1.kiro.dev",
            "q.us-east-1.amazonaws.com",
            "runtime.us-east-1.kiro.dev",
        ],
    }
}

/// The server an agent cannot do without.
pub fn server(kind: ReaderKind) -> &'static str {
    match kind {
        ReaderKind::Claude => "api.anthropic.com",
        ReaderKind::Antigravity => "cloudcode-pa.googleapis.com",
        ReaderKind::Kiro => "runtime.us-east-1.kiro.dev",
    }
}

pub fn find_binary(name: &str) -> Result<PathBuf> {
    let found = if name.contains('/') {
        Some(PathBuf::from(name))
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
        })
    };
    found
        .filter(|path| path.is_file())
        .with_context(|| format!("cannot find {name}"))
}

/// A seccomp program that allows only Unix, IP and netlink sockets. WSL's channel to Windows uses
/// another kind (vsock), which a private network does not block. `io_uring` is refused because it
/// can open sockets without the call checked here.
fn seccomp_filter() -> Result<Vec<u8>> {
    ensure!(cfg!(target_arch = "x86_64"), "the sandbox needs x86_64");
    const LOAD: u16 = 0x20;
    const IF_EQUAL: u16 = 0x15;
    const IF_AT_LEAST: u16 = 0x35;
    const RETURN: u16 = 0x06;
    const ALLOW: u32 = 0x7fff_0000;
    const KILL: u32 = 0x8000_0000;
    const EPERM: u32 = 0x0005_0001;
    const ENOSYS: u32 = 0x0005_0026;
    // (operation, jump if true, jump if false, value)
    let program: [(u16, u8, u8, u32); 15] = [
        (LOAD, 0, 0, 4), // architecture
        (IF_EQUAL, 1, 0, 0xc000_003e),
        (RETURN, 0, 0, KILL),
        (LOAD, 0, 0, 0), // system call
        (IF_AT_LEAST, 9, 0, 0x4000_0000),
        (IF_EQUAL, 8, 0, 425), // io_uring_setup
        (IF_EQUAL, 0, 6, 41),  // socket
        (LOAD, 0, 0, 16),      // socket family
        (IF_EQUAL, 4, 0, 1),   // Unix
        (IF_EQUAL, 3, 0, 2),   // IPv4
        (IF_EQUAL, 2, 0, 10),  // IPv6
        (IF_EQUAL, 1, 0, 16),  // netlink
        (RETURN, 0, 0, EPERM),
        (RETURN, 0, 0, ALLOW),
        (RETURN, 0, 0, ENOSYS),
    ];
    let mut bytes = Vec::new();
    for (operation, yes, no, value) in program {
        bytes.extend(operation.to_ne_bytes());
        bytes.extend([yes, no]);
        bytes.extend(value.to_ne_bytes());
    }
    Ok(bytes)
}
