# Set up the GitHub gate

The integrator opens pull requests as a GitHub App, so you can approve them: GitHub does not let anyone approve their own pull request. A rule on `main` then requires your approval and green CI. Try it on a throwaway repo first.

## 1. A pilot repo

Create a new public repo, such as `arah-pilot`, with a README so it has a `main` branch. Clone it into WSL, add a `.balancer.toml` and copy `.github/workflows/ci.yml` from this repo, adjusted to the pilot's checks.

## 2. The GitHub App

1. Open GitHub → Settings → Developer settings → GitHub Apps → **New GitHub App**.
2. Name it, for example `arah-integrator-<you>`. Homepage URL: the GitHub address of this repo (`multi-code-agent-arah`) or of your pilot repo. It is only shown on the App's public page and changes nothing about what the App can do. Untick **Webhook → Active**.
3. **Repository permissions:** Contents *Read and write*, Pull requests *Read and write*, Metadata *Read-only*. Leave everything else at *No access*: in particular not Administration (it could change the rules) and not Workflows (it could change CI).
4. **Where can this GitHub App be installed?** *Only on this account*. Create it.
5. Note the **App ID** at the top of its page.
6. **Generate a private key**. Move the downloaded file into WSL and lock it:
   ```sh
   mkdir -p ~/.config/arah-integrator
   mv /mnt/c/Users/<you>/Downloads/<app>.*.private-key.pem ~/.config/arah-integrator/key.pem
   chmod 600 ~/.config/arah-integrator/key.pem
   ```
   Delete the copy in Downloads. Never commit it or show it to an agent; the balancer's sandbox hides `~/.config` from agents.
7. **Install App** → choose *Only select repositories* → the pilot repo. The installation's address ends in its **installation ID** (`…/installations/<id>`).

## 3. The integrator's config

`~/.config/arah-integrator/config.toml`:

```toml
app_id = 123456
installation_id = 7890123
private_key = "/home/<you>/.config/arah-integrator/key.pem"
```

## 4. The rule on `main`

In the pilot repo: Settings → Rules → Rulesets → **New branch ruleset**.

- Name `gate 4`, Enforcement *Active*, Target *Default branch*.
- **Bypass list:** add *Repository admin* with *For pull requests only*, so you can still merge your own pull requests. Do not add the App.
- Tick **Restrict deletions**, **Block force pushes**, **Require a pull request before merging** with 1 required approval and **Dismiss stale approvals when new commits are pushed**, and **Require status checks to pass** with the checks from CI (`balancer`, `integrator`, or the pilot's own). The checks appear in the list once CI has run once.

## 5. Prove it by trying

Phase 4 is done when an agent-made pull request cannot merge without your approval. With a finished run in the pilot repo:

1. `integrator open <run>` and read what it would open.
2. `integrator open <run> --yes`. The pull request appears, opened by the App.
3. Before approving, try to merge it: GitHub must refuse.
4. Try to merge it with the App's own sign-in, through GitHub's API: GitHub must refuse. The integrator has no merge command, so this needs a one-off request; ask Claude for it.
5. Approve it and wait for CI: now it can merge.
6. Push a new commit to the branch: the approval must be dismissed.

Once all six behave, add the same App installation and ruleset to this repo.
