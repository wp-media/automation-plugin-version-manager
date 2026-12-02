# Site-deployment E2E harness

A reproducible WordPress-over-SSH target for the site-deployment work ([plan](../../../docs/plans/site-deployment.md), phase P0). It runs in Docker:

- **db:** MariaDB 12.3.3 (LTS).
- **target:** WordPress 7.1.3 on PHP 8.4, WP-CLI 2.12.0, OpenSSH and sudo, with three sites, twelve login users and fixture plugins.
- **qa** (optional, profile `qa`): a copy of the shared QA site, see [QA mirror](#qa-mirror).

`verify.sh` re-checks, over real SSH, the facts the plan's remote design relies on (plan §3.5). Almost every check asserts; the few INFO checks only record versions or network-dependent behavior.

## Quick start

```sh
tests/e2e/sites/harness.sh up        # build + start (≈ 15 s once built), write .state/
tests/e2e/sites/verify.sh            # all checks (≈ 2 min); -v prints every observation
tests/e2e/sites/harness.sh ssh deploy
tests/e2e/sites/harness.sh down      # discard everything
```

**Requirements:**
- Docker Engine ≥ 25 with Compose ≥ 2.23.1 (`configs.content`).
- bash ≥ 3.2, an OpenSSH client and python3 ≥ 3.9.
- Works on macOS and Linux.

**Always go through `harness.sh`.** It creates the SSH key the target trusts, so a bare `docker compose up` fails on purpose.

**Each checkout gets its own compose project** (`apvm-e2e-<checksum of the path>`), so worktrees never touch each other's containers. Two harnesses running at once need different ports.

## Commands

| Command | Does |
|---|---|
| `harness.sh up` | Builds the target and starts both services. Waits until they are healthy, writes `.state/`, smoke-tests SSH, then writes `.state/env`. Running it again is a no-op. |
| `harness.sh up --qa` | Builds and starts only the QA mirror, then the same files. `up` and `up --qa` may both run, in either order: after each, `known_hosts`, `known_hosts_qa`, `ssh_config` and `.state/env` are rebuilt from the services that run, with the ports and site path they run with (read from the containers). A failed `up` drops only the service it was starting. |
| `harness.sh down` | Removes every container (the mirror's too) and `.state/env`. All site state lives in the containers, so it is gone. |
| `harness.sh env` | Prints the exports tests use: `eval "$(tests/e2e/sites/harness.sh env)"`. With the target: `APVM_E2E_SITES=1`, `APVM_E2E_SSH_HOST`, `APVM_E2E_SSH_PORT`, `APVM_E2E_HTTP_PORT`, `APVM_E2E_KNOWN_HOSTS`. With the mirror: `APVM_E2E_QA=1`, `APVM_E2E_QA_SSH_PORT`, `APVM_E2E_QA_HTTP_PORT`, `APVM_E2E_QA_SITE_PATH`, `APVM_E2E_QA_KNOWN_HOSTS`. Always: `APVM_E2E_SSH_KEY`, `APVM_E2E_SSH_CONFIG`. It fails while the harness is down. |
| `harness.sh ssh USER [CMD]` | SSH as a harness user (aliases `apvm-e2e-<user>` in `.state/ssh_config`). `ssh --qa [CMD]` logs in to the mirror (alias `apvm-qa`). |
| `harness.sh reset [SITE…]` | Restores target sites (default: all), files and database, to their post-install snapshot in ≈ 0.3 s. Also restores the shared state checks may touch (see below). `reset qa` restores the mirror the same way. |
| `harness.sh logs` | Container logs (the mirror's included), including sshd's. |
| `verify.sh [-v] [GROUP…]` | Runs the checks of `harness sudo perms shells wpcli wpuser family ssh`. Writes `report.md` and `ssh-stderr/*.txt` to the results dir. Exits 1 if any check fails. Needs the target (`up`). |
| `verify.sh [-v] --qa` | Runs only group `qa` on the QA mirror (`up --qa`), see [QA mirror](#qa-mirror). Needs `APVM_BIN`. |

**What a reset restores:**
- each site's files (owners and modes included) and database;
- every user's `~/.wp-cli`;
- `ftpuser`'s home mode;
- sudo timestamps;
- the chown sentinel;
- `/tmp/apvm.*` staging dirs, `/tmp/apvm-lock-*` locks and `/tmp/apvm-e2e-*`.

**One `verify.sh` at a time per checkout.** It takes a lock in `.state/`. While it runs, `harness.sh reset` and `down` refuse. It resets the sites before every group and when it ends. On SIGINT or SIGTERM it resets them and exits 130.

**Environment:**
- `APVM_E2E_SSH_PORT` (default `2722`) and `APVM_E2E_HTTP_PORT` (default `8722`), read by `up`; `verify.sh` uses what `up` recorded in `.state/env`.
- `APVM_E2E_RESULTS_DIR`: where `verify.sh` writes its results (default `.state/results`). CI points it outside the repo, because `upload-artifact` skips dot-folders.
- `APVM_E2E_WORDPRESS_IMAGE`: build on another `wordpress:*-apache` image. Example, PHP 8.5: `wordpress:7.1.3-php8.5-apache@sha256:c12bed9c5af9d76261221c2af3a6216a074dd80b4fc2459588b3cbf2dd8e1798`.
- `APVM_E2E_BACKWPUP_FREE_ZIP` + `APVM_E2E_BACKWPUP_PRO_ZIP`: enable `family.real-backwpup` with real builds, e.g. `~/.apvm/cache/backwpup/releases/5.7.6/backwpup-{free,pro-en}-5.7.6.zip`.

## QA mirror

`harness.sh up --qa` builds and starts service `qa` (compose profile `qa`): one container shaped like the shared QA site (plan §3.7, P13), reached over SSH like the target, so E2E runs need no real site. Build ≈ 1–2 min the first time, start ≈ 30 s.

- **Stack:** Ubuntu 24.04, nginx 1.24, PHP-FPM 8.5 for the web (`ppa:ondrej/php`), PHP 8.3 for WP-CLI 2.12.0 (`update-alternatives`), MySQL 8.0 on the local socket, OpenSSH 9.6, sudo 1.9.
- **Login:** `ubuntu` (bash, umask `0002`, groups incl. `sudo`, `www-data`, `root`, `adm`). `sudo -n -l` lists QA's Defaults (incl. `use_pty`, `!log_allowed`) and two rules, `(ALL : ALL) ALL` and `(ALL) NOPASSWD: ALL`, so `sudo -n -u www-data -g www-data` works.
- **Site:** `APVM_E2E_QA_SITE_PATH` (default `/var/www/html/qa-site`; below `/var/www/html`, `[A-Za-z0-9._+-]` components), `www-data:www-data`, `0777` everywhere except `wp-content/debug.log` (`0644`); `/var/www/html` `www-data:www-data 0777`, `/var/www` `root:root 0777`. PHP-FPM runs with umask `022`. URL `http://127.0.0.1:<qa http port>`; admin is user 1, a subscriber user 2, `@example.test` emails, random passwords never printed.
- **Plugins, themes:** WordPress 7.2-RC3 and the plugins of `qa/plugins.lock` (pinned by SHA-256, the helper plugin by `tree-sha256`, a digest of its files: a commit id would name its repository through GitHub search), statuses checked at first start. `backwpup-helper` comes in only with `APVM_E2E_BACKWPUP_HELPER_REPO` (its repository URL) set at `up --qa`. More plugins: put lock rows in the untracked `.state/qa.plugins.local`; `up --qa` copies it to the git-ignored `qa/.local/plugins.lock`, installed after `plugins.lock`. A pin mismatch fails the build, naming the URL and both digests; `qa-pins.yml` watches the pins daily ([qa/README.md](qa/README.md#pins)).
- **Ports:** `APVM_E2E_QA_SSH_PORT` and `APVM_E2E_QA_HTTP_PORT`, default the base ports + 1000 (`3722`, `9722`); every port must be 1-65535 without a leading 0. Changing the HTTP port or the site path needs `down` + `up --qa`.
- **Lifecycle:** downloads happen only at build. The first start installs the site and snapshots it (`reset qa` restores files, database and the shared state: `/tmp/apvm*`, `~/.wp-cli`, sudo timestamps); a restarted container keeps its state and is healthy again in seconds (`/run` is a tmpfs); a stop shuts MySQL down cleanly. Health = sshd, nginx, `php-fpm8.5` and `200` from WordPress.
- **Host keys** go to `.state/known_hosts_qa`, not `known_hosts`: the target's file must hold only the target's keys (`ssh_e2e`'s `UpdateHostKeys` test counts them).

**Checks** (`APVM_BIN=$PWD/target/debug/apvm tests/e2e/sites/verify.sh --qa`, ≈ 1 min; CI job `e2e-qa-mirror`), group `qa` in `checks/qa.sh`:

| Check | Asserts |
|---|---|
| `qa.self-test` | `qa/tests/self-test.sh` passes; `qa/.local/plugins.lock` is git-ignored; `plugins.lock`'s slugs equal `capture.sh --slugs` |
| `qa.facts` | `capture.sh` on the mirror: its `contract.*` lines equal `qa/facts.txt`, minus `qa/facts.ignore` (`if-absent:` lines only for plugins the build left out, per the image's `installed.lock`). The capture lands in `<results>/qa-capture.txt` |
| `qa.info` | INFO: the capture's `info.*` lines (package builds, kernel, architecture, free space) |
| `qa.identity` | `apvm server add` / `site add --no-test` / `site test --json` (home, inventory and cache in the run's scratch dir): login `ubuntu`, `www-data:www-data` via sudo, `plugins.lock`'s WordPress version, ready. apvm accepts only `[A-Za-z0-9._/\:+-]` local paths, so the checkout path must too |
| `qa.wpcli-output` | INFO: `wp plugin list --format=json` with plugins loaded; FAIL unless the JSON is the last stdout line |
| `qa.reset` | a changed `index.php` and `blogname` come back after `apvm-qa reset` |

The run resets the mirror before and after the group, and on SIGINT/SIGTERM (exit 130).

**Known differences from QA:** no HTTPS (siteurl scheme), a loopback URL, no other vhosts or PHP-FPM pools, no redis server, the admin-surface plugins only when supplied in `.state/qa.plugins.local`, synthetic content and users.

## Sites

| Site | Path | URL | Owner:group | Layout |
|---|---|---|---|---|
| `single` | `/var/www/single` | `http://single.test` | `www-data:www-data` | Official image modes (755/644), plus a must-use plugin and an `advanced-cache.php` drop-in |
| `multi` | `/var/www/multi` | `http://multi.test` | `www-data:www-data` | Subdirectory multisite with subsite `sub1` |
| `ftpsite` | `/home/ftpuser/public_html` | `http://ftpsite.test` | `ftpuser:www-data` | Dirs `2775`, files `0664`. The home dir is `0750 ftpuser:www-data`, so Apache can reach it but `deploy` needs root to `stat` it |

**Databases** are `wp_<site>` (user `wp`, password `wp`) on a tmpfs. A restarted database restarts the target, which restores the sites from their snapshots.

**Apache** serves each site by name, for manual inspection only; no check uses HTTP. Pick a site with a `Host` header: `curl -H 'Host: single.test' http://127.0.0.1:8722/`. Subsite URLs on `multi` need rewrite rules, which are not configured.

## Users

All of them log in with the harness key only. sudo logs to `/var/log/apvm-e2e-sudo.log` in the target.

| User | Shell | sudo | Purpose |
|---|---|---|---|
| `deploy` | bash | `(www-data)`, `(ftpuser)` NOPASSWD; root only for `chown`, `stat` | The plan's documented least-privilege operator (§6.2), with the plain `(ftpuser)` Runas form; root `chown` is granted although apvm never uses it, so `ownership_e2e` can prove that from sudo's log |
| `mixed` | bash | `(ftpuser : www-data)` NOPASSWD; `(www-data)` with a password | The explicit Runas form, and a password rule `sudo -n -l` still lists |
| `plain` | bash | none | No sudo at all |
| `pwsudo` | bash | `ALL`, with a password | `sudo -n` must fail |
| `ttyreq` | bash | `(www-data)` NOPASSWD + `requiretty` | `sudo -n` without a TTY must fail |
| `fishy`, `zshy`, `tcshy`, `dashy` | fish, zsh, tcsh, dash | `(www-data)` NOPASSWD | Login shells that parse the remote command |
| `noisy` | bash | `(www-data)` NOPASSWD | `.bashrc` prints to stdout and stderr on every command |
| `ftpuser` | bash | none | Owns `ftpsite`; primary group `ftpuser`, member of `www-data` |
| `root` | bash | — | Exercises the `runuser -u U -g G` identity path |

## Fixture plugins

Fixture plugins live in `fixtures/plugins/<slug>/`. `lib/fixture_zip.py` zips them with one top-level `<slug>/` folder:
- `--variant` overlays `fixtures/variants/<slug>/<variant>/`;
- `--version` rewrites the `Version:` header;
- hidden files are skipped and symlinks refused;
- the same inputs give the same bytes on the same Python/zlib build.

| Slug | Purpose |
|---|---|
| `basic` | Counts activations and deactivations in options; `uninstall.php` deletes them |
| `guarded` + `guarded-pro` | Mirrors BackWPup 5.7 free/pro. See below. |
| `network-only` | `Network: true` |
| `parent` / `child` | `Requires Plugins: parent` |
| `fatal-activate` | The activation hook throws |
| `fatal-load` | Activates cleanly, then breaks every request while active (health check, recovery). It can be reactivated after a no-load deactivation |
| `writes-content` | Activation writes into `wp-content/` (side-effect ownership) |

`guarded` and `guarded-pro` share:
- a main-file guard and a class;
- no activation hook, but an install routine that runs on `init` when the stored version differs from the loaded edition's;
- data;
- an `uninstall.php` that cleans the shared data only when no edition is loaded.

Their events go to `apvm_fx_guarded_log`. `guarded-pro` has variants `de`/`en`, told apart by `inc/License.php`.

## How `verify.sh` talks to the target

It uses the plan's execution contract (§6.1), so the checks exercise the shapes apvm will use:
- **Delivery:** scripts go to `sh -s` on stdin, behind a random nonce line, with `LC_ALL=C`. A check can require that the nonce came back (`expect_ran`), so an SSH failure never passes as a remote result.
- **Commands:** WP-CLI runs from `/` with stdin closed, as the site identity (`sudo -n -u OWNER -g GROUP --`), isolated from WP-CLI user configs and packages (`env WP_CLI_CONFIG_PATH=/dev/null wp --skip-packages`). Exit 255 maps to 254.
- **Uploads:** they follow the staging design (§6.6): `mktemp -d` as the identity, then the bytes over the SSH stdin into `sh -c '… tee …'`, then a SHA-256 comparison.

The helpers live in `lib/verify.sh`, and each check group is a file in `checks/`.

**Checks that need an SSH client home of their own** (`checks/ssh.sh`: what a jump host reads from `~/.ssh`, `accept-new` with a known_hosts file that keeps nothing, multiplexing's socket path limit, masters, `MaxSessions` fallback, a `-N` starter, and a jump host's lost reason under `ControlPersist`) run the target's own OpenSSH client inside the container, as a throwaway user `apvm-e2e-client` that the check creates and removes (`in_target_client`, scripts in `lib/client_*.sh`). `ssh.system-config-include` runs `lib/client_system_config.sh` as root in the target: it changes the owner and mode of the target's `/etc/ssh/ssh_config` for a throwaway user `apvm-e2e-sysconf` (and, in that user's home, the mode of a file of its own, for Debian's exception to the include check), and restores the file (and removes the users) when it ends; its backup is `/etc/ssh/ssh_config.apvm-e2e-orig`, outside what `harness.sh reset` deletes, so a run killed before its cleanup is undone by the next one. ssh takes `~` from the password database, never from `HOME`, so this is the only way to test them without writing the real `~/.ssh` of whoever runs `verify.sh`. Checks that run this machine's client only read `~/.ssh` (`-F /dev/null` or a generated config keeps the user's ssh_config out) and write only to their scratch directory (`ssh.agent-isolation` also starts a throwaway `ssh-agent` on a socket in `/tmp/apvm-e2e-agent.*`, and stops it and removes the directory before it ends).

## Rust E2E tests

`crates/sites/tests/ssh_e2e.rs` runs apvm's SSH transport (plan P3.3) against the harness through this machine's ssh client: a script and an upload, ssh's own `UpdateHostKeys` default when apvm uses ssh's own known_hosts files (in the sandbox's home), an unknown host key refused and then recorded with `accept-new`, a changed key, a key marked `@revoked`, a wrong key, a key file others can read, a closed port, the target as its own jump host, an ssh_config that tries to take the session away (`SessionType none`, `StdinNull yes`, `ForkAfterAuthentication yes`, a 1 s `ChannelTimeout`), a timed-out call through a jump host that must leave no ssh process (`pgrep`), a transport without `ssh_config_file`, which includes the sandbox's `~/.ssh/config` and this machine's system ssh_config (read only), and multiplexing (P3.4: a master `ssh -O check` finds live after the first call, calls and an upload sharing it, a jump host with multiplexing requested (not shared, so its unknown key is still `ssh_host_key_unknown`), a master killed mid-call, a master whose connection a local relay silently drops, stopped by the call that timed out on it; a call through a jump host killed for its timeout while another runs, which must finish; a `SIGSTOP`ped master bypassed and replaced; an ssh_config whose `Match command "sh -s"` adds a jump host turning multiplexing off (OpenSSH 10+; skipped on older clients); an ssh_config with a slow `Match exec` (4 s) that must not make a live master look stuck; the sockets go in the sandbox, and the masters are killed when each test ends). It is gated on the variables `harness.sh env` prints:

```sh
tests/e2e/sites/harness.sh up
eval "$(tests/e2e/sites/harness.sh env)" && cargo test -p apvm-sites --test ssh_e2e
```

Every transport there gets a temporary home, its own empty ssh_config file and temporary known_hosts files; each test checks that the generated configuration names them before ssh runs. CI's `e2e-sites` job runs these tests after `verify.sh`.

`crates/sites/tests/probe_e2e.rs` runs the probe (plan P4.2) the same way: `deploy` → `www-data` through `sudo -u -g`, `deploy` on `ftpsite` through root's `stat`, `ftpuser` without a prefix, `root` through `runuser`, the sudo refusals of `plain`, `pwsudo`, `mixed`, `ttyreq` and of a `run_as` user outside `deploy`'s rules, a `WP_PLUGIN_DIR` moved in wp-config.php (pinned and not), an explicit owner, a hostile `~/.wp-cli` config and package (with a control run that proves they work), missing tables, a path without WordPress, a missing `wp_cli`, and the unusual login shells. Tests that change a site reset it with `harness.sh reset`; they run one at a time:

```sh
eval "$(tests/e2e/sites/harness.sh env)" && cargo test -p apvm-sites --test probe_e2e
```

`crates/cli/tests/cli_remote_e2e.rs` runs the CLI's connection tests (plan P4.3) through the real `apvm` binary the same way, read-only, each in a sandbox home with its own inventory, known_hosts copy and empty ssh_config file: `server test` as `deploy` and `plain`, `site test` of `single` (`sudo -u www-data -g www-data`) and `ftpsite` (`sudo -u ftpuser -g www-data`, through root's `stat`), `plain`'s missing sudoers rule, an unknown host key refused and then recorded with `--trust-new-host-key`, and the probe on `site add` (saved for `multi`, not saved for a path without WordPress):

```sh
eval "$(tests/e2e/sites/harness.sh env)" && cargo test -p apvm --test cli_remote_e2e
```

`crates/cli/tests/cli_wp_e2e.rs` runs `apvm wp activate | deactivate` (plan P7.2) the same way on `single`, with the fixture plugins copied in as root (`guarded`/`guarded-pro` under BackWPup's slugs, so apvm's family rules apply): hooks run once and repeats are no-ops, `Requires Plugins` order, a failing activation, a failed boot check and its `--no-load` recovery, the confirmed switch (pro's install routine runs at the boot check) and `--keep-siblings`. It changes `single`: its tests run one at a time and reset it before and after (the CLI's E2E files share `crates/cli/tests/common/harness.rs`):

```sh
eval "$(tests/e2e/sites/harness.sh env)" && cargo test -p apvm --test cli_wp_e2e
```

**Adding a check:**
1. Write a `check_*` function. It returns 0 (PASS), 1 (FAIL), 2 (INFO: recorded, no expectation) or 3 (SKIP). It asserts with `expect_eq`, `expect_match` and `expect_ran`, and records observations with `note`.
2. Register it in the file's `group_*` function.
3. Start with `reset_sites SITE` if it changes a site.

## Maintenance

- **Pins:** the base images and the Dockerfile frontend are pinned by digest, and WP-CLI by version + SHA-512. Debian packages are not pinned (superseded versions leave the mirrors); `harness.versions` records the sudo and OpenSSH versions each run used. After a bump:
  1. Run `verify.sh`.
  2. Record any changed fact in the plan's §3.5 results.
- **QA mirror pins** (`qa/Dockerfile`, `qa/plugins.lock`): the Ubuntu digest, the PPA key fingerprint, WordPress and plugin SHA-256s, the helper's `tree-sha256` (recompute with `tree_digest` in `qa/apvm-qa.sh`; never a commit id). Ubuntu and PPA packages are not pinned. Re-sync from QA with the plan's P13.2 capture.
- **Linting:** CI runs `shellcheck -x` on every script. Locally, also lint `target/Dockerfile` with hadolint and the workflow with actionlint.
- **Security:** everything here is test-only.
  - The published ports bind to loopback. Local processes can still reach the containers' bridge network, where WordPress logins are `admin`/`admin`.
  - The root SSH login accepts only the per-checkout key in `.state/`, which is git-ignored.
  - The database credentials are fixed.
