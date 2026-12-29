# QA mirror: facts capture, pins

`capture.sh` records the shared QA site's facts that the mirror must match ([plan](../../../../docs/plans/site-deployment.md) §3.7, P13.2). The repo is public: nothing here may name the QA host, domain, site path, addresses or SSH alias.

| File | Role |
|---|---|
| `capture.sh` | Read-only, sanitized capture (POSIX `sh`, dash-safe). Prints sorted `class.key=value` lines after a self-check |
| `facts.txt` | Baseline: the `contract.*` lines of QA's last capture (committed) |
| `facts.ignore` | Contract keys the mirror may report differently, each with a reason; `if-absent:<slug>` lines apply only when that plugin is left out of the build |
| `tests/self-test.sh` | Self-check fixtures, helper unit tests and baseline checks; with `tests/pins.sh`, the pin tests (no network) |
| `pin-watch.sh` | `apvm-qa.sh check-pins` plus the GitHub issue ([Pins](#pins)) |

## Usage

```sh
sh tests/e2e/sites/qa/capture.sh --slugs          # the fixed slug set (KIND:SLUG)
tests/e2e/sites/qa/tests/self-test.sh             # must pass before any QA run
ssh "$ALIAS" sh -s -- "$SITE_PATH" [KIND:SLUG…] < tests/e2e/sites/qa/capture.sh
```

Exit: `0` ok · `1` usage or runtime error · `3` self-check failed · `4` sudo refused the files' owner. stdout is empty unless the exit is `0`.

**Output:** `contract.*` is what the mirror must match (versions as major.minor, `wp.version` exact, plugin/theme version and status, PHP extensions, ini and pool values, allowlisted constants, file modes, login and owner identity, sudo rule shapes, tool presence). `info.*` is recorded only: full package versions, point release, kernel, CPU architecture (the mirror may build for another), free space, `plugins.unlisted`.

**Never writes:** no temp files or heredocs; WP-CLI runs only as the files' owner (`sudo -n -u <owner> -g <group>`, from `wp-content/plugins`), with `WP_CLI_CONFIG_PATH=/dev/null --skip-packages --skip-plugins --skip-themes`, `--skip-update-check` on lists, never `plugin status`, constants only via `config list --fields=name,type` / `config get`.

## Self-check

Runs before anything is printed; stderr names the check, literal name and key, never a value (a key that holds a literal shows as `<withheld>`).

- **Forbidden literals**, read on the server into shell variables only and compared with shell builtins (no `grep` argv, so nothing shows in `ps` and a leading `-` cannot fail open):
  - whole token, matched against a line's value split on every byte outside `[A-Za-z0-9_-]` (`\001` and `\177`, which bash cannot split on, are mapped to spaces first); a token matches when it is the literal or holds it as a `-`-joined part (`V-*`, `*-V`, `*-V-*`), so `"host"`, `root@host`, `host.sock`, `host-fpm.sock` still match, while `_` and letters do not join (`wp_x`, `xwp`). Keys are not checked: they are built from fixed names and slugs, and a short `DB_USER` like `wp` is part of `wp-content`. Literals: `hostname`, `-s`, `-f`, the site directory, the siteurl host, `hostname -I` addresses, `DB_NAME`, `DB_USER`;
  - substring, on the whole line: any of those holding such a byte (FQDNs, dotted names, IPv4 and IPv6 addresses), the siteurl host's registrable domain (last two labels: sibling vhosts), the site path, and the value of every wp-config.php constant outside the non-secret allowlist (`DB_PASSWORD`, salts, keys, license constants, anything new), a multi-line value line by line.
- **Fails closed, never open:** a token literal that equals a fixed value word, or a `-`-joined part of one, fails every capture (e.g. a hostname `ubuntu` hits `contract.os.id=ubuntu`, a `DB_USER` `www` hits `www-data`). stderr names the literal and key; resolve it in `capture.sh` (drop or recode that fact), never by weakening the rule.
- **Patterns** on lines whose key does not end in `.version`: IPv4, IPv6, email, 32+ character token.
- **`.version` values:** `^[0-9][0-9A-Za-z.+:~-]{0,63}$`, no `::`, no run of 20 alphanumerics.

## Re-sync (manual, needs QA access; never in CI)

Before each release, and when a QA run and a mirror run disagree (the beta tester moves QA to each RC: that drift is re-synced on purpose).

1. `tests/e2e/sites/qa/tests/self-test.sh` passes.
2. `. tests/e2e/sites/.state/qa.env` (untracked: `APVM_QA_SSH_ALIAS`, `APVM_QA_SITE_PATH`).
3. No-write proof, start: on QA, record `date -u +%s`, `stat -c '%U:%G %a %s %Y' <site>/wp-content/debug.log`, `who`, `ps -u <login> -o pid,lstart,args` and whether `~/.sudo_as_admin_successful` exists. Keep these local: they name hosts and sessions.
4. `ssh "$APVM_QA_SSH_ALIAS" sh -s -- "$APVM_QA_SITE_PATH" < tests/e2e/sites/qa/capture.sh > tests/e2e/sites/.state/results/qa-capture.txt` (exit 0).
5. No-write proof, end (judged by stdout; unreadable dirs make `find` exit non-zero):
   - `find <site> /tmp "$HOME" \( -path "$HOME/.warp" -o -path "$HOME/.local/state/warp-terminal" \) -prune -o -newermt @<epoch> -user <login> -print` prints nothing. The pruned paths belong to a terminal app's remote agent, which an interactive session of the login user keeps writing on its own; any other hit fails the proof. The one expected login-user write: Ubuntu's sudo may create `~/.sudo_as_admin_successful` on a user's first admin sudo, when it is absent (record whether it existed before);
   - record `who` and `ps -u <login> -o pid,lstart,args` before and after, so a hit can be tied to another session;
   - the `debug.log` line is unchanged (a size or mtime change is fine only when PHP-FPM wrote it: its owner stays `www-data`).
6. `grep '^contract\.' …/qa-capture.txt > tests/e2e/sites/qa/facts.txt`; review the diff line by line (it is public).
7. Update the pins (Dockerfile, `plugins.lock`, your `.state/qa.plugins.local`), rebuild, `verify.sh --qa`, update plan §3.7.

A slug set change edits `QA_PLUGINS`/`QA_THEMES` in `capture.sh` and `plugins.lock` together; a web PHP move edits `WEB_FPM`/`WEB_POOL`.

## Pins

Pinned downloads: `plugins.lock`'s zips (WordPress core included, `sha256:`) and WP-CLI (the Dockerfile's `WP_CLI_VERSION`/`WP_CLI_SHA512`, equal to `../target/Dockerfile`'s, which the self-test checks). The build fetches each with `apvm-qa.sh`'s `fetch_pinned`: download to `<dest>.part`, compare, move. A mismatch fails the build with `pin mismatch for <URL>`, `expected:` and `actual:` and writes nothing. The git row (`tree-sha256:`) prints both digests, not its URL.

- **Check now:** `bash tests/e2e/sites/qa/apvm-qa.sh check-pins [LOCK DOCKERFILE]` downloads every pin (≈ 10 s, nothing kept). Exit `0` all match, `2` a mismatch, `3` only downloads failed (network: nothing compared), `1` error (bad lock or ARG, a failing hash tool: never reported as a mismatch). It skips the git row (its repository is a build ARG) and the local lock. curl limits: `CHECK_CURL_LIMITS` (≈ 90 s per URL, kept inside the job's `timeout-minutes` by the self-test); the build uses the looser `BUILD_CURL_LIMITS`.
- **Daily watch:** `.github/workflows/qa-pins.yml` (06:23 UTC and `workflow_dispatch`) runs `pin-watch.sh`. On a mismatch it fails and opens or updates one issue, titled `QA mirror: a pinned download no longer matches upstream`, with the report and the steps below. When everything matches again, it comments and closes the issue; it comments on an update only when the mismatches change. Download failures fail the run but open no issue; a failed `gh` call fails it with `::error::issue sync failed`. The exact title is the key, among the issues that GitHub Actions opened: closing the issue while a pin still differs makes the next run open a new one, and a retitled issue is never closed automatically. It never re-pins, and it only warns early: a re-pack between runs still fails the next CI build. GitHub disables scheduled workflows after 60 days without repository activity; re-enable it in the Actions tab.
- **Re-pin (manual):** confirm the new digest, then compare the zip's files with the SVN tag (`svn export https://plugins.svn.wordpress.org/<slug>/tags/<version>`, `svn log -v` for what changed). The plugin header must keep the version. Record what you verified in the commit (example: `fix(e2e): re-pin mainwp-child 6.5 after wordpress.org re-packed its zip`).
