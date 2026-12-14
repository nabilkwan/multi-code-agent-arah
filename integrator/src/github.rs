//! GitHub, signed in as a GitHub App.

use std::cell::OnceCell;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::Config;
use crate::forge::{Forge, Identity, Pull, PullRef, Remote, State};

const AGENT: &str = "arah-integrator";

#[derive(Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Claims {
    pub iat: u64,
    pub exp: u64,
    pub iss: String,
}

/// Proves to GitHub that this is the App, for 9 minutes; GitHub allows at most 10.
pub fn app_token(app_id: u64, key: &[u8], now: u64) -> Result<String> {
    let claims = Claims {
        // Earlier, in case GitHub's clock is a little behind.
        iat: now - 60,
        exp: now + 9 * 60,
        iss: app_id.to_string(),
    };
    let key = EncodingKey::from_rsa_pem(key).context("the App's private key is not a PEM key")?;
    Ok(jsonwebtoken::encode(
        &Header::new(Algorithm::RS256),
        &claims,
        &key,
    )?)
}

pub struct GitHub {
    config: Config,
    owner: String,
    repo: String,
    http: ureq::Agent,
    token: OnceCell<String>,
}

impl GitHub {
    pub fn new(config: Config, owner: String, repo: String) -> Self {
        let http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            config,
            owner,
            repo,
            http,
            token: OnceCell::new(),
        }
    }

    fn call(&self, method: &str, path: &str, bearer: &str, body: Option<Value>) -> Result<Value> {
        let url = format!("{}{path}", self.config.api);
        let auth = format!("Bearer {bearer}");
        let mut response = match (method, body) {
            ("GET", None) => self
                .http
                .get(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/vnd.github+json")
                .header("User-Agent", AGENT)
                .call()?,
            ("POST", body) => self
                .http
                .post(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/vnd.github+json")
                .header("User-Agent", AGENT)
                .send_json(body.unwrap_or(json!({})))?,
            _ => bail!("unsupported request"),
        };
        let status = response.status();
        let value: Value = response.body_mut().read_json().unwrap_or(Value::Null);
        if !status.is_success() {
            let message = value["message"].as_str().unwrap_or("no message");
            bail!("GitHub refused {method} {path}: {status} {message}");
        }
        Ok(value)
    }

    fn app(&self) -> Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        app_token(self.config.app_id, &self.config.read_key()?, now)
    }

    /// A token for the repos the App is installed on, valid for an hour.
    fn token(&self) -> Result<&str> {
        if let Some(token) = self.token.get() {
            return Ok(token);
        }
        let path = format!(
            "/app/installations/{}/access_tokens",
            self.config.installation_id
        );
        let answer = self.call("POST", &path, &self.app()?, None)?;
        let token = answer["token"].as_str().context("GitHub sent no token")?;
        Ok(self.token.get_or_init(|| token.to_string()))
    }
}

impl Forge for GitHub {
    fn identity(&self) -> Result<Identity> {
        let app = self.call("GET", "/app", &self.app()?, None)?;
        let slug = app["slug"].as_str().context("GitHub sent no App name")?;
        let name = format!("{slug}[bot]");
        let user = self.call("GET", &format!("/users/{name}"), self.token()?, None)?;
        let id = user["id"].as_u64().context("GitHub sent no bot id")?;
        Ok(Identity {
            email: format!("{id}+{name}@users.noreply.github.com"),
            name,
        })
    }

    fn remote(&self) -> Result<Remote> {
        let login = format!("x-access-token:{}", self.token()?);
        let login = base64::engine::general_purpose::STANDARD.encode(login);
        Ok(Remote {
            url: format!("https://github.com/{}/{}.git", self.owner, self.repo),
            settings: vec![
                ("credential.helper".into(), String::new()),
                (
                    "http.https://github.com/.extraHeader".into(),
                    format!("Authorization: Basic {login}"),
                ),
            ],
        })
    }

    fn open_pull(&self, pull: &Pull) -> Result<PullRef> {
        let path = format!("/repos/{}/{}/pulls", self.owner, self.repo);
        let body = json!({
            "title": pull.title,
            "body": pull.body,
            "head": pull.head,
            "base": pull.base,
            "maintainer_can_modify": false,
        });
        let answer = self.call("POST", &path, self.token()?, Some(body))?;
        let url = answer["html_url"]
            .as_str()
            .context("GitHub sent no address")?;
        Ok(PullRef {
            repo: format!("{}/{}", self.owner, self.repo),
            number: answer["number"].as_u64().context("GitHub sent no number")?,
            url: url.to_string(),
        })
    }

    fn state(&self, number: u64, ours: &str) -> Result<State> {
        let path = format!("/repos/{}/{}/pulls/{number}", self.owner, self.repo);
        let pull = self.call("GET", &path, self.token()?, None)?;
        if pull["merged"].as_bool() == Some(true) {
            let commits = self.call(
                "GET",
                &format!("{path}/commits?per_page=100"),
                self.token()?,
                None,
            )?;
            let commits = commits.as_array().context("GitHub sent no commits")?;
            return Ok(merged(commits, ours));
        }
        Ok(match pull["state"].as_str() {
            Some("open") => State::Open,
            Some("closed") => State::Closed,
            other => bail!("GitHub sent an unknown state: {other:?}"),
        })
    }
}

/// Merges from the base branch, such as GitHub's "Update branch", add no work of their own.
fn merged(commits: &[Value], ours: &str) -> State {
    let added = commits.iter().any(|c| {
        c["sha"].as_str() != Some(ours) && c["parents"].as_array().is_some_and(|p| p.len() == 1)
    });
    if added {
        State::MergedAfterChanges
    } else {
        State::Merged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_commits_with_work_count_as_changes() {
        let commit =
            |sha: &str, parents: usize| json!({"sha": sha, "parents": vec![json!({}); parents]});
        let ours = commit("a1", 1);
        assert_eq!(merged(std::slice::from_ref(&ours), "a1"), State::Merged);
        assert_eq!(
            merged(&[ours.clone(), commit("b2", 2)], "a1"),
            State::Merged
        );
        assert_eq!(
            merged(&[ours, commit("c3", 1)], "a1"),
            State::MergedAfterChanges
        );
    }
    use crate::temp::TempDir;
    use jsonwebtoken::{DecodingKey, Validation};
    use std::process::Command;

    #[test]
    fn the_app_token_names_the_app_and_expires_soon() {
        let temp = TempDir::new().unwrap();
        let private = temp.path().join("key.pem");
        let public = temp.path().join("pub.pem");
        let made = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&private)
            .arg("2048")
            .output()
            .unwrap();
        assert!(made.status.success());
        let made = Command::new("openssl")
            .args(["rsa", "-pubout", "-in"])
            .arg(&private)
            .arg("-out")
            .arg(&public)
            .output()
            .unwrap();
        assert!(made.status.success());

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = app_token(42, &std::fs::read(&private).unwrap(), now).unwrap();
        let key = DecodingKey::from_rsa_pem(&std::fs::read(&public).unwrap()).unwrap();
        let mut rules = Validation::new(Algorithm::RS256);
        rules.set_required_spec_claims(&["exp", "iss"]);
        rules.set_issuer(&["42"]);
        let claims = jsonwebtoken::decode::<Claims>(&token, &key, &rules)
            .unwrap()
            .claims;
        assert!(claims.iat < now && claims.exp > now);
        assert!(claims.exp - claims.iat <= 600);
        assert!(app_token(42, b"not a key", now).is_err());
    }
}
