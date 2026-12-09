use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::{SignedDuration, Timestamp};

const BIN: &str = env!("CARGO_BIN_EXE_balancer");
const ALL_ROLES: &str = "\"plan\", \"code\", \"review\", \"test\", \"fix\"";

/// Each Kiro test checks that no tmux server is left, so they cannot run in parallel.
static TMUX_LOCK: Mutex<()> = Mutex::new(());

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "balancer-it-{tag}-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Env {
    _tmp: TempDir,
    config_dir: PathBuf,
    state_dir: PathBuf,
    bin_dir: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        let tmp = TempDir::new(tag);
        let config_dir = tmp.path.join("config");
        let state_dir = tmp.path.join("state");
        let bin_dir = tmp.path.join("bin");
        for dir in [&config_dir, &state_dir, &bin_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        Self {
            _tmp: tmp,
            config_dir,
            state_dir,
            bin_dir,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .env("BALANCER_CONFIG_DIR", &self.config_dir)
            .env("BALANCER_STATE_DIR", &self.state_dir);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    /// Runs the binary and also returns its pid, so tmux sockets can be checked.
    fn run_with_pid(&self, args: &[&str]) -> (u32, Output) {
        let mut command = self.command();
        command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        let pid = child.id();
        (pid, child.wait_with_output().unwrap())
    }

    fn write_config(&self, text: &str) {
        fs::write(self.config_dir.join("config.toml"), text).unwrap();
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.bin_dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "expected success\nstdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

fn assert_failure(output: &Output) {
    assert!(
        !output.status.success(),
        "expected failure\nstdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

fn future(hours: i64) -> String {
    (Timestamp::now() + SignedDuration::from_hours(hours)).to_string()
}

fn config(agents: &str) -> String {
    format!("reserve_percent = 15\ncache_minutes = 5\nstale_hours = 24\n\n{agents}")
}

fn agent_block(name: &str, reader: &str, binary: &Path, family: &str, roles: &str) -> String {
    format!(
        "[agents.{name}]\nreader = \"{reader}\"\nbinary = \"{}\"\nfamily = \"{family}\"\nlevel = \"high\"\nroles = [{roles}]\n",
        binary.display()
    )
}

fn log_line(log: Option<&Path>) -> String {
    match log {
        Some(path) => format!("echo run >> \"{}\"\n", path.display()),
        None => String::new(),
    }
}

fn antigravity_script(
    env: &Env,
    name: &str,
    log: Option<&Path>,
    remaining: f64,
    reset: &str,
) -> PathBuf {
    let json = serde_json::json!({
        "num_turns": 0,
        "command": {
            "data": {
                "groups": [{
                    "name": "Test",
                    "buckets": [{
                        "window": "weekly",
                        "remaining_fraction": remaining,
                        "reset_time": reset,
                    }]
                }]
            }
        }
    });
    env.script(
        name,
        &format!("{}cat <<'JSON'\n{json}\nJSON", log_line(log)),
    )
}

/// The reset times are computed when the script runs, so they stay relative to now.
fn claude_script(env: &Env, name: &str, log: Option<&Path>) -> PathBuf {
    let body = format!(
        r#"{}SESSION=$(date -u -d '+3 hours' '+%b %d, %I:%M%P')
WEEK=$(date -u -d '+4 days' '+%b %d, %I:%M%P')
cat <<JSON
{{"is_error":false,"num_turns":0,"result":"Subscription\n\nCurrent session: 20% used · resets $SESSION (UTC)\nCurrent week (all models): 30% used · resets $WEEK (UTC)\n"}}
JSON"#,
        log_line(log)
    );
    env.script(name, &body)
}

/// A tiny stand-in for Kiro's interactive UI: it redraws the typed command, then the usage screen.
fn kiro_normal_script(env: &Env, name: &str) -> PathBuf {
    let body = r#"stty -icanon -echo
printf 'ask a question or describe a task\n'
first=$(dd bs=1 count=1 2>/dev/null)
rest=$(dd bs=1 count=5 2>/dev/null)
printf '\033[2J\033[H%s%s' "$first" "$rest"
dd bs=1 count=1 >/dev/null 2>&1
printf '\033[2J\033[H'
RESET=$(date -u -d '+40 days' +%F)
cat <<SCREEN
Estimated Usage | resets on $RESET | KIRO TEST
Credits (125.50 of 1000 covered in plan)
Bonus credits
Example-Bonus: 100/1000 credits used, expires in 24 days
SCREEN
sleep 30"#;
    env.script(name, body)
}

fn kiro_trust_script(env: &Env, name: &str, log: &Path) -> PathBuf {
    env.script(
        name,
        &format!(
            "printf 'Trust this workspace?\\n'\ncat > \"{}\"\n",
            log.display()
        ),
    )
}

fn kiro_early_exit_script(env: &Env, name: &str) -> PathBuf {
    env.script(
        name,
        "printf 'ask a question or describe a task\\n'\nexit 0",
    )
}

fn running_balancer_tmux_servers() -> Vec<String> {
    let mut running = Vec::new();
    let roots = [std::env::temp_dir(), PathBuf::from("/tmp")];
    for root in roots {
        let Ok(tmp) = fs::read_dir(root) else {
            continue;
        };
        for entry in tmp.flatten() {
            if !entry.file_name().to_string_lossy().starts_with("tmux-") || !entry.path().is_dir() {
                continue;
            }
            let Ok(sockets) = fs::read_dir(entry.path()) else {
                continue;
            };
            for socket in sockets.flatten() {
                let name = socket.file_name().to_string_lossy().into_owned();
                if name.starts_with("balancer-") && tmux_server_is_up(&name) {
                    running.push(name);
                }
            }
        }
    }
    running
}

fn tmux_server_is_up(name: &str) -> bool {
    Command::new("tmux")
        .args(["-L", name, "list-sessions"])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn assert_no_balancer_tmux_servers(pid: u32) {
    let own_socket = format!("balancer-{pid}-0");
    for _ in 0..20 {
        if !tmux_server_is_up(&own_socket) && running_balancer_tmux_servers().is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "tmux servers still running: {:?} (own socket {own_socket})",
        running_balancer_tmux_servers()
    );
}

fn tmux_test_guard() -> std::sync::MutexGuard<'static, ()> {
    TMUX_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn init_creates_config_and_refuses_to_overwrite() {
    let env = Env::new("init");
    let output = env.run(&["init"]);
    assert_success(&output);
    assert!(stdout(&output).contains("Created"));

    let config_path = env.config_dir.join("config.toml");
    let original = fs::read_to_string(&config_path).unwrap();
    assert!(original.contains("[agents.claude]"));
    assert_eq!(original, include_str!("../config.example.toml"));
    assert!(env.state_dir.join("workspace").is_dir());

    let second = env.run(&["init"]);
    assert_failure(&second);
    assert!(stderr(&second).contains("cannot create"));
    assert_eq!(fs::read_to_string(&config_path).unwrap(), original);
}

#[test]
fn status_and_pick_use_fake_claude_and_antigravity() {
    let env = Env::new("status-pick");
    let claude = claude_script(&env, "claude-fake", None);
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&format!(
        "{}{}",
        agent_block("claude", "claude", &claude, "anthropic", ALL_ROLES),
        agent_block("antigravity", "antigravity", &agy, "google", ALL_ROLES)
    )));

    let status = env.run(&["status"]);
    assert_success(&status);
    let text = stdout(&status);
    for expected in [
        "claude",
        "antigravity",
        "session",
        "week",
        "Test weekly",
        "80%",
        "70%",
        "50%",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }

    let plan = env.run(&["pick", "--role", "plan"]);
    assert_success(&plan);
    assert!(stdout(&plan).contains("Pick: antigravity"));

    let code = env.run(&["pick", "--role", "code"]);
    assert_success(&code);
    let text = stdout(&code);
    assert!(text.contains("Pick: antigravity"), "{text}");
    assert!(text.contains("Reviewer: claude"), "{text}");

    let review = env.run(&["pick", "--role", "review", "--author", "antigravity"]);
    assert_success(&review);
    let text = stdout(&review);
    assert!(text.contains("Pick: claude"), "{text}");
    assert!(text.contains("antigravity: is the author"), "{text}");
}

#[test]
fn recent_readings_are_reused_until_refresh() {
    let env = Env::new("cache");
    let log = env.bin_dir.join("runs.log");
    let agy = antigravity_script(&env, "agy-fake", Some(&log), 0.5, &future(48));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));

    assert_success(&env.run(&["status"]));
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);

    assert_success(&env.run(&["status"]));
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count(),
        1,
        "the reader ran again although its reading was recent"
    );

    assert_success(&env.run(&["status", "--refresh"]));
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);

    assert_success(&env.run(&["status"]));
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
}

#[test]
fn failed_reader_falls_back_to_saved_reading() {
    let env = Env::new("fallback");
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));
    assert_success(&env.run(&["status"]));

    env.script("agy-fake", "exit 1");
    let status = env.run(&["status", "--refresh"]);
    assert_success(&status);
    let errors = stderr(&status);
    assert!(errors.contains("warning: antigravity:"), "{errors}");
    assert!(errors.contains("Using the reading from"), "{errors}");
    assert!(stdout(&status).contains("Test weekly"));
    assert!(!stdout(&status).contains("usage unknown"));
}

#[test]
fn failed_reader_without_saved_reading_is_unknown() {
    let env = Env::new("no-saved");
    let agy = env.script("agy-fake", "exit 1");
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));

    let status = env.run(&["status", "--refresh"]);
    assert_success(&status);
    assert!(stdout(&status).contains("usage unknown"));
    assert!(stderr(&status).contains("warning: antigravity:"));

    let pick = env.run(&["pick", "--role", "plan", "--refresh"]);
    assert_failure(&pick);
    assert!(stdout(&pick).contains("antigravity: usage is unknown"));
    assert!(stderr(&pick).contains("no agent can take this"));
}

#[test]
fn expired_saved_reading_is_not_used() {
    let env = Env::new("expired");
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));
    assert_success(&env.run(&["status"]));

    let usage_path = env.state_dir.join("usage.json");
    let mut usage: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&usage_path).unwrap()).unwrap();
    usage["antigravity"]["taken_at"] =
        serde_json::Value::String((Timestamp::now() - SignedDuration::from_hours(25)).to_string());
    fs::write(&usage_path, serde_json::to_string_pretty(&usage).unwrap()).unwrap();

    env.script("agy-fake", "exit 1");
    let status = env.run(&["status", "--refresh"]);
    assert_success(&status);
    assert!(stdout(&status).contains("usage unknown"));
    assert!(!stderr(&status).contains("Using the reading from"));

    let pick = env.run(&["pick", "--role", "plan", "--refresh"]);
    assert_failure(&pick);
    assert!(stderr(&pick).contains("no agent can take this"));
}

#[test]
fn saved_reading_whose_limit_reset_is_not_used() {
    let env = Env::new("limit-reset");
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));
    assert_success(&env.run(&["status"]));

    let usage_path = env.state_dir.join("usage.json");
    let mut usage: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&usage_path).unwrap()).unwrap();
    usage["antigravity"]["limits"][0]["resets_at"] =
        serde_json::Value::String((Timestamp::now() - SignedDuration::from_mins(1)).to_string());
    fs::write(&usage_path, serde_json::to_string_pretty(&usage).unwrap()).unwrap();

    env.script("agy-fake", "exit 1");
    let status = env.run(&["status", "--refresh"]);
    assert_success(&status);
    assert!(stdout(&status).contains("usage unknown"));
    assert!(!stderr(&status).contains("Using the reading from"));

    let pick = env.run(&["pick", "--role", "plan", "--refresh"]);
    assert_failure(&pick);
    assert!(stderr(&pick).contains("no agent can take this"));
}

#[test]
fn corrupt_state_files_do_not_crash() {
    let env = Env::new("corrupt");
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));
    fs::write(env.state_dir.join("usage.json"), "this is not json{").unwrap();
    fs::write(env.state_dir.join("picks.json"), "[not json").unwrap();

    let status = env.run(&["status"]);
    assert_success(&status);
    assert!(stderr(&status).contains("saved usage ignored"));
    assert!(stdout(&status).contains("Test weekly"));

    let pick = env.run(&["pick", "--role", "plan"]);
    assert_success(&pick);
    assert!(stdout(&pick).contains("Pick: antigravity"));
    let picks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(env.state_dir.join("picks.json")).unwrap())
            .unwrap();
    assert!(picks.get("antigravity").is_some());
}

#[test]
fn review_requires_author_and_excludes_author() {
    let env = Env::new("review-author");
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));

    let missing = env.run(&["pick", "--role", "review"]);
    assert_failure(&missing);
    assert!(stderr(&missing).contains("--author is required for a review"));

    let unknown = env.run(&["pick", "--role", "review", "--author", "nobody"]);
    assert_failure(&unknown);
    assert!(stderr(&unknown).contains("unknown author"));

    let myself = env.run(&["pick", "--role", "review", "--author", "antigravity"]);
    assert_failure(&myself);
    assert!(stdout(&myself).contains("antigravity: is the author"));
    assert!(stderr(&myself).contains("no agent can take this"));
}

#[test]
fn reserve_and_credit_exhaustion_are_enforced() {
    let env = Env::new("reserve");
    let agy = antigravity_script(&env, "agy-fake", None, 0.10, &future(24));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &agy,
        "google",
        ALL_ROLES,
    )));

    let plan = env.run(&["pick", "--role", "plan"]);
    assert_failure(&plan);
    assert!(stdout(&plan).contains("below the 15% reserve"));

    let fix = env.run(&["pick", "--role", "fix", "--author", "antigravity"]);
    assert_success(&fix);
    assert!(stdout(&fix).contains("Pick: antigravity"));

    let empty = antigravity_script(&env, "agy-fake", None, 0.0, &future(24));
    env.write_config(&config(&agent_block(
        "antigravity",
        "antigravity",
        &empty,
        "google",
        ALL_ROLES,
    )));
    let fix = env.run(&[
        "pick",
        "--role",
        "fix",
        "--author",
        "antigravity",
        "--refresh",
    ]);
    assert_failure(&fix);
    assert!(stdout(&fix).contains("antigravity: out of credits"));
}

#[test]
fn kiro_normal_screen_is_read_and_tmux_server_stops() {
    let _guard = tmux_test_guard();
    let env = Env::new("kiro-normal");
    let kiro = kiro_normal_script(&env, "kiro-fake");
    env.write_config(&config(&agent_block(
        "kiro", "kiro", &kiro, "amazon", ALL_ROLES,
    )));

    let (status_pid, status) = env.run_with_pid(&["status"]);
    assert_success(&status);
    let text = stdout(&status);
    assert!(text.contains("kiro"), "{text}");
    assert!(text.contains("plan"), "{text}");
    assert!(text.contains("bonus"), "{text}");
    assert!(text.contains("87%"), "{text}");
    assert!(text.contains("90%"), "{text}");
    assert_no_balancer_tmux_servers(status_pid);

    let (pick_pid, pick) = env.run_with_pid(&["pick", "--role", "plan", "--refresh"]);
    assert_success(&pick);
    assert!(stdout(&pick).contains("Pick: kiro"));
    assert_no_balancer_tmux_servers(pick_pid);
}

#[test]
fn kiro_trust_prompt_is_not_accepted() {
    let _guard = tmux_test_guard();
    let env = Env::new("kiro-trust");
    let log = env.bin_dir.join("typed-keys.log");
    let kiro = kiro_trust_script(&env, "kiro-fake", &log);
    env.write_config(&config(&agent_block(
        "kiro", "kiro", &kiro, "amazon", ALL_ROLES,
    )));

    let (pid, status) = env.run_with_pid(&["status"]);
    assert_success(&status);
    let errors = stderr(&status);
    assert!(errors.contains("warning: kiro:"), "{errors}");
    assert!(errors.contains("trust"), "{errors}");
    assert!(stdout(&status).contains("usage unknown"));
    let typed = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        typed.is_empty(),
        "the trust prompt was answered; keys reached the script: {typed:?}"
    );
    assert_no_balancer_tmux_servers(pid);
}

#[test]
fn kiro_early_exit_is_an_error() {
    let _guard = tmux_test_guard();
    let env = Env::new("kiro-early");
    let kiro = kiro_early_exit_script(&env, "kiro-fake");
    env.write_config(&config(&agent_block(
        "kiro", "kiro", &kiro, "amazon", ALL_ROLES,
    )));

    let (pid, pick) = env.run_with_pid(&["pick", "--role", "plan", "--refresh"]);
    assert_failure(&pick);
    let errors = stderr(&pick);
    assert!(errors.contains("warning: kiro:"), "{errors}");
    assert!(errors.contains("no agent can take this"), "{errors}");
    assert!(!errors.contains("panicked"), "{errors}");
    assert_no_balancer_tmux_servers(pid);
}

#[test]
fn two_kiro_agents_can_be_read_together() {
    let _guard = tmux_test_guard();
    let env = Env::new("kiro-two");
    let kiro = kiro_normal_script(&env, "kiro-fake");
    env.write_config(&config(&format!(
        "{}{}",
        agent_block("one", "kiro", &kiro, "amazon", ALL_ROLES),
        agent_block("two", "kiro", &kiro, "amazon", ALL_ROLES)
    )));

    let (pid, status) = env.run_with_pid(&["status"]);
    assert_success(&status);
    assert_eq!(stderr(&status), "");
    assert_eq!(stdout(&status).matches("bonus").count(), 2);
    assert_no_balancer_tmux_servers(pid);
}

#[test]
fn equal_reviewers_take_turns() {
    let env = Env::new("turns");
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&format!(
        "{}{}{}",
        agent_block("a", "antigravity", &agy, "x", "\"code\""),
        agent_block("b", "antigravity", &agy, "y", "\"review\""),
        agent_block("c", "antigravity", &agy, "z", "\"review\"")
    )));

    for reviewer in ["b", "c", "b"] {
        let pick = env.run(&["pick", "--role", "code"]);
        assert_success(&pick);
        let text = stdout(&pick);
        assert!(text.contains(&format!("Reviewer: {reviewer}")), "{text}");
    }
}

#[test]
fn missing_reviewer_is_explained() {
    let env = Env::new("no-reviewer");
    let agy = antigravity_script(&env, "agy-fake", None, 0.5, &future(48));
    env.write_config(&config(&agent_block(
        "a",
        "antigravity",
        &agy,
        "x",
        ALL_ROLES,
    )));

    let pick = env.run(&["pick", "--role", "code"]);
    assert_failure(&pick);
    assert!(stderr(&pick).contains("no agent from another model family is available to review"));
}
