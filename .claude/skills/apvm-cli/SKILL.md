---
name: apvm-cli
description: Build, inspect and manage versions of the WP-Media WordPress plugins apvm knows (BackWPup `free`/`pro-de`/`pro-en`, WP Rocket, Imagify) with the apvm CLI (Automation Plugin Version Manager), and manage plugins on WordPress sites over SSH. Covers `apvm build` (PR, branch, tag, commit, release), `apvm list`/`info` (plugins), `apvm cache` (info/clean/gc/verify/repair/clear), `apvm config` (token, cache dir), `apvm container` (its Docker images), `apvm license` (WP Rocket, a default), `apvm server`/`site`/`group` (the site inventory; `test` checks it, `site unlock` frees a lock), `apvm wp` (list, check, install, activate, remove plugins; check/fix ownership; `run` any WP-CLI command), `apvm skill`/`update`/`uninstall`. Use when the user mentions apvm, asks to build BackWPup / WP Rocket / Imagify, runs any apvm subcommand, or hits an apvm error (token, cache, build, SSH, site).
when_to_use: Requests like "build backwpup from PR 123", "download imagify's latest release", "which plugins does apvm know", "clean the apvm cache", "set my GitHub token for apvm", "update apvm", "install the apvm skill", "build WP Rocket with my license", "set my default license", "add a server, WP site or group to apvm", "which plugins are on qa", "is backwpup-pro active on shop", "install backwpup-pro.zip on qa", "activate, deactivate or uninstall backwpup-pro on qa", "fix ownership on qa", "run wp cache flush on qa", or any `apvm [subcommand]` call. Also for plugin artifacts under `~/.apvm/`.
allowed-tools: Bash(apvm *)
---

# APVM CLI

`apvm` is the **Automation Plugin Version Manager**: a Rust CLI that builds
the WP-Media WordPress plugins it knows about (BackWPup with `free`, `pro-de`,
`pro-en` variants; WP Rocket; Imagify) from any of its supported git
references (PR, branch, tag, commit, GitHub Release) and manages a
SQLite-indexed artifact cache. This skill is the authoritative reference for
its command surface; treat the source-of-truth as `apvm <command> --help` and
`crates/cli/src/commands/*.rs`.

Binary path (after install): `~/.apvm/bin/apvm`. Version in this repo: **3.10.0**.

---

## Global conventions

- **`--verbose`** (also `--verbose` after the subcommand) — show full command
  output instead of the spinner. Applies to every subcommand.
- **`--json`** — one JSON document on stdout instead of text, for every command
  (so the tables below do not list it): [JSON output](#json-output).
- **`--version` / `-V`** — print version, supported on every subcommand.
- **`NO_COLOR=<non-empty>`** — disable ANSI colors (`https://no-color.org`;
  an empty `NO_COLOR=` does not count). Colors are also auto-disabled per
  stream: stdout output when stdout is not a TTY, stderr status lines
  (`✓`/`info`/`warn`/`error`, prompts) when stderr is not a TTY.
- Exit codes: `0` success, `1` any error (verify exits 1 when issues found),
  `2` invalid arguments (e.g. `cache clean --builds --releases`), `141` when
  the reader of apvm's output went away (`apvm list | head -1`): apvm stops
  quietly — like a process killed by SIGPIPE — after cleaning up. A command
  that had already failed keeps `1`; `apvm cache` subcommands write their
  output best-effort and finish regardless, as do `server`, `site`, `group`,
  `wp` and every command with `--json`. `apvm wp status|is-*` differ:
  `1` only "not met", `2` any refusal, `3` undetermined.
- Typed values shown back in output or errors (project, git ref, version,
  variants, slug, target ids) are escaped (control and invisible characters
  as `\u{…}`) and cut, `…` marking a cut: a git ref after 256 characters,
  anything else after 64. Real names show unchanged; git accepts longer
  refs and some invisible characters (e.g. U+0085), shown cut or escaped.
- `RUST_LOG=debug|trace` — enable tracing (`tracing-subscriber` `EnvFilter`).
  Log lines go to **stderr** (stdout keeps only the command's output), and
  follow the same color rules as other stderr output.
- **`APVM_CACHE_DIR=<path>`** — override the cache directory for one
  invocation. Takes precedence over the config `cache-dir` and the default
  `~/.apvm/cache`. Honored by both `apvm build` and `apvm cache`.
  **Prefer the user's real cache — do not set this by default.** The user's
  configured cache (or `~/.apvm/cache`) is the intended target for normal use,
  so builds are reused across invocations. Only override `APVM_CACHE_DIR` when
  the user, a system prompt, or a `CLAUDE.md` or `AGENTS.md` explicitly says to
  use an isolated cache (e.g. developing/testing *apvm itself*, where a throwaway dir avoids
  warming the developer's real cache: `APVM_CACHE_DIR="$(mktemp -d)" apvm ...`).
- **Automatic update check** — every command except `update`/`uninstall`
  and a `--quiet` `wp is-installed`/`is-active`
  performs a **non-blocking, background** check for a newer release, at most
  **once per hour** (throttled via `~/.apvm/update-check.json`). It never
  updates anything; when a newer version is known it prints a boxed notice to
  **stderr** as the last output, suggesting `apvm update`. The check and notice
  are skipped when stderr is not a TTY (pipes/CI) and never change the exit
  code — only `apvm update` itself can fail.
- **`APVM_INVENTORY=<path>`** — use another site inventory file instead of
  `~/.apvm/inventory.json` for one invocation (all `apvm server`, `apvm site`, `apvm group` and `apvm wp` commands). An
  empty value means the default; a relative path is relative to the current
  directory. Like `APVM_CACHE_DIR`, only set it when asked to isolate (tests,
  CI, developing apvm itself).
- **`APVM_LICENSES=<path>`** — use another license file instead of
  `~/.apvm/licenses.json` for one invocation ([`apvm license`](#apvm-license-subcmd));
  empty means the default. For isolation as above, and where the default cannot
  be private or belongs to another user (containers, WSL).
- **`APVM_NO_UPDATE_CHECK=<non-empty>`** — disable the automatic update check
  and its notice entirely (e.g. `APVM_NO_UPDATE_CHECK=1`). `NO_COLOR` also
  applies to the notice.

### JSON output

Use `--json` whenever you read a result, as scripts should; without it when you
show the output to the user. It goes before or after the subcommand (for `wp run`
before `--`).

```sh
status=0; doc=$(apvm wp status -g qa akismet --expect active --json) || status=$?
```

1. **Exit status:** the same as in text.
2. **`.error`** (`code`, `message`, `problems`): refused, or failed before there was
   a result. **`.ok == false`:** the result says what failed. **`.aborted`:** the
   question was declined.
3. **`.notices[]`** (`kind`, `message`), only when there are any: warnings, and what
   to do next (`hint`).
4. **Do not parse stderr:** progress, questions and the same errors.
5. **Questions** need a terminal: without one the command is refused, nothing done.
   `confirmation_required`: pass `-y` once the user agrees to the change (a wp change:
   `--dry-run --json` shows the plan). `not_approved`: code to build from somewhere
   else; pass `--trust-fork` only if the user trusts it (`-y` never does).

Every document, code and exit status, with `jq` examples:
[references/json.md](references/json.md); those of `wp` and of the inventory's reads:
[references/sites.md](references/sites.md) ("JSON of …").

### Default paths

| Path                       | Purpose                                     |
|----------------------------|---------------------------------------------|
| `~/.apvm/`                 | APVM home                                   |
| `~/.apvm/config.json`      | Configuration file (saved as `0600` wherever the system allows it, else `config set`/`unset` warn `Other users may be able to read the GitHub token in …`) |
| `~/.apvm/update-check.json`| Background update-notifier state (throttle) |
| `~/.apvm/cache/`           | Default artifact cache store (SQLite)       |
| `~/.apvm/inventory.json`   | Site inventory: servers, sites, groups (`0600`; `APVM_INVENTORY` overrides) |
| `~/.apvm/licenses.json`    | WP Rocket licenses, keys included (`0600`; `APVM_LICENSES` overrides). Never read or print it |
| `~/.apvm/licenses.json.default` | The name of the default license (`0600`; follows `APVM_LICENSES`) |
| `~/.apvm/ssh-mux/`         | Shared SSH connections' sockets (`0700`)    |
| `~/.apvm/logs/sites/`      | Run logs of `apvm wp` commands (`<UTC time>-<command>.log`; a later run of the same command in the same second gets `-2`, `-3`, … up to `-100`; `0600`, newest 50 kept) |

---

## Commands

### `apvm build <PLUGIN> <GIT_REF> [OUTPUT]`

Build a plugin from a git reference. This is the primary command.

| Argument    | Required | Default | Notes                                                 |
|-------------|----------|---------|-------------------------------------------------------|
| `<PLUGIN>`  | yes      | —       | Registered name (e.g., `backwpup`, `wp-rocket`, `imagify`) |
| `<GIT_REF>` | yes      | —       | PR, branch, tag, commit, or `release:` ref            |
| `[OUTPUT]`  | no       | `.`     | Output directory for build artifacts (ignored with `--warm-cache`, warned) |

| Option              | Description                                                                                          |
|---------------------|------------------------------------------------------------------------------------------------------|
| `-v`, `--ver <VER>` | Package version. Optional for every plugin. BackWPup: defaults to `9.99.99` (dev version) when omitted, ignored for `release:` downloads (the release's own version is used). WP Rocket / Imagify: auto-detected from source; when given, rewritten into the source. Refused with `+apvm-` in it (reserved for apvm's cache). |
| `--variants <LIST>` | Comma-separated variants to build (BackWPup defaults: `free,pro-en`). Ignored when the plugin has no variants. |
| `--no-cache`        | Bypass the artifact cache for this build (still warms it unless `cache` is off in config). No effect with `--repo` or `--from-repo` (never cached). |
| `--warm-cache`      | Prime the cache **without producing output** — same build, but no artifacts are written to `[OUTPUT]`. **Conflicts with `--no-cache`** (warming *is* caching). |
| `--trust-fork`      | Build code that doesn't come from the registry repository's owner (other owners' fork PRs; `--repo` clones of another origin; `--from-repo` repositories of another owner) **without asking** (scripts, CI). Without it such code asks `[y/N]` when stdin and stderr are terminals and fails otherwise. Its build runs without credential variables (`GITHUB_TOKEN`, `SSH_AUTH_SOCK`, …); not a sandbox: [`--container`](#in-a-container---container) keeps your files out of its reach. |
| `--repo <DIR>`      | Build `<GIT_REF>` from a **local clone** instead of GitHub (relative to the CWD; any dir inside it: its root is used and shown). **Never cached.** **Conflicts with `--warm-cache`.** |
| `--uncommitted`     | With `--repo` (**required**): add staged, unstaged and untracked (not ignored) changes on top of `HEAD`; `<GIT_REF>` must resolve to `HEAD`'s commit. |
| `--from-repo <OWNER/REPO>` | Build `<GIT_REF>` (PR, branch, tag, commit; **not** `release:`) from **another github.com repository** (e.g. a GitHub Security Advisory temporary private fork). **Never cached.** **Conflicts with `--repo` and `--warm-cache`.** See below. |
| `--license <NAME>`  | Put a stored WP Rocket license ([`apvm license`](#apvm-license-subcmd)) into the delivered zip. Only `wp-rocket`; **conflicts with `--warm-cache`**. Also in `apvm wp install`. See [below](#wp-rocket-with-its-license---license). |
| `--no-license`      | Leave the [default license](#wp-rocket-with-its-license---license) out of the zip, if one is set. Every plugin, `--warm-cache` too; **conflicts with `--license`**. Also in `apvm wp install`. |
| `--container`       | Run the build commands in a **throwaway container** (Docker or Podman) with the plugin's lowest PHP. Also in `apvm wp install`. See [below](#in-a-container---container). |
| `--no-container`    | Build on this system though `container` is `true` in config. **Conflicts with `--container`.** Also in `apvm wp install`. |
| `--timeout <SECS>`  | Stop the build when it takes longer **in all**, a wait for an identical build included. Default `3600`; whole seconds, 1 to 86400 (24 h, no "off"). `--build-timeout` in `apvm wp install`. |
| `--step-timeout <SECS>` | Stop the build when **one step** takes longer. Default `1800`; same values. `--timeout` still ends the whole build: raise both for a step over 1 h. `--build-step-timeout` in `apvm wp install`. |

> **A normal build already caches.** You do **not** need `--warm-cache` to
> persist what you built — every successful `apvm build` writes its artifacts to
> the cache (unless `cache` is off in config). `--warm-cache` is *only* for the
> case where you want to populate the cache but do **not** want the built files
> delivered to an output directory (e.g. pre-warming CI, or seeding the cache
> for a later build). If you want the artifacts on disk, run a normal build.
> With the cache off or unusable, `--warm-cache` still builds and exits 0 but
> stores nothing: a `⚠` line says why, and the summary starts with `Cache not
> warmed` (`--json`: each `path` is `null`). It starts with `Cache partly warmed`
> when only some files are in the cache (e.g. another process removed the rest
> meanwhile): the others are marked `(not cached)`.

**Time limits:** 1 h for the whole build, 30 min for each step (GitHub lookup,
opening the `--repo` clone, clone, checkout, tool install, build command,
release download, making the container image, copying into and out of it). At a limit the build is stopped, its processes killed:
`Error: The build was stopped: step 'npm ci' did not finish within 30 min (raise
it with --step-timeout <SECS>)` (or `… it did not finish within 1 h (raise it
with --timeout <SECS>)`), exit 1; ignore zips already in `[OUTPUT]`. Not
covered: the `[y/N]` question (the build after it has new limits) and what comes
before the build starts (`gh`, the lock of a cache that does not exist yet).
Opening the `--repo` clone comes before it too: stopped at the same limits, on a
clock of its own (`step 'resolve the reference'`; e.g. a dead network mount).
`apvm wp install <PLUGIN> <GIT_REF>` has the same limits as `--build-timeout`
and `--build-step-timeout` (same values and defaults): they limit the build and
opening the `--repo` clone, never the work on the sites. At a limit:
`build_timed_out`, no site changed, and an `advice:` line names the option to
raise.

#### In a container (`--container`)

Only the plugin's npm/composer commands run in there; the system needs git and Docker or Podman, no
PHP, Composer or npm. Git, the token, licenses, the cache and the delivery stay on the system.
All options above work with it. **Suggest it** for untrusted code, when the system's PHP is not the
plugin's lowest one, and when build tools are missing.

**On Windows it is the recommended way, for every plugin:** builds directly on Windows are little tested
in real use, WP Rocket is packaged in another way there, and Imagify cannot be built there at all. So on
Windows pass `--container` by default if an engine is there (`apvm container` tells), and suggest
`apvm config set container true` to the user, once. Without an engine suggest Docker Desktop; with
`--no-container` WP Rocket and BackWPup build on Windows itself (never suggest it for code of others).
Only builds need a container: release downloads, sites, licenses and the cache run on Windows directly.

- Precedence: `--container`/`--no-container`, then config `container`, else the system. Engine:
  config `container-engine`, else Docker, or Podman if Docker cannot be used.
- PHP: always the lowest the plugin supports (`Requires PHP` of the commit; none given: 7.4 and a `⚠`).
- First build: `Making the build image, once: about 90 MB to download, 370 MB of disk while it is
  made, 210 MB kept by docker (apvm container clean removes it)`. It does not ask. Another PHP, or an
  apvm version with another image, makes one again; old ones are removed by themselves.
- Summary, after `Version:`: `Container: PHP 7.4 (docker)`; `Container: yes` when all came from the
  cache. Container and system builds are cached apart; a cached one needs no engine.
- `release:…`, or a bare version with a release, is a download: no container, no engine, no note.
- **Protects** your files, environment, keys, apvm's token and cache. **Does not** keep scripts from
  the internet, your network, services on this machine (on macOS and Windows count on those that listen
  only on `127.0.0.1` too), or from putting anything into the zip. So
  the trust question stays: `Building it runs that fork's npm/composer scripts in a container: …`.
- `⚠ podman cannot limit memory and processes of a build where it runs its containers …` (`--json`: a
  `build` notice): normal for a Podman machine on Windows and a rootless Podman without a systemd
  session. The build goes on; only the limits against accidents are missing (4 GiB, 2 048 processes).
- No usable engine: exit 1 (`container_unavailable`), **never built on the system instead**, also
  when a container is only the default. Trusted code gets the line `Or use --no-container: it builds
  on this machine, with your permissions`; never suggest that for code of others.
- apvm in a container itself: `--container` is refused; config `container true` builds there, with
  `Note: apvm runs in a container itself, so it builds here`.
- An unknown name in config `container-engine` (by hand, or from a newer apvm) stops a build only
  when it needs an engine: not a release, nor one from the cache.
- `backwpup` needs three private libraries: apvm fetches them with its GitHub token (also for
  `--repo`), which stays outside. No token, or one that cannot read them: `backwpup needs the private
  repository wp-media/…, which apvm's GitHub token cannot read: use a token that can`
  (`build_failed`). Untrusted code gets them too: the question adds `It also gets the 3 private
  libraries backwpup needs, with their history, and could send them out.`, and the build warns `⚠ This
  code gets the 3 private libraries …` (`--json`: a `build` notice).
- `build_failed` too without a usable `composer.lock` (`backwpup needs its composer.lock for a build
  in a container, …`), or one that does not name GitHub's archive of a library (`backwpup's
  composer.lock does not name GitHub's archive of inpsyde/…`): update that library with a Composer that
  has a GitHub token. Versions before 4.1.1 need other private libraries: not in a container.
- **On the system** Composer needs a GitHub token of its own for them (`composer config --global
  github-oauth.github.com <TOKEN>`), as apvm does not hand its own to it; `--container` is the way
  without it.
- `apvm wp install <PLUGIN> <GIT_REF>` takes both options and the config the same way
  ([details](references/sites.md#apvm-wp-install--install-plugin-zips-and-apvm-builds)): a build that
  is not possible in a container touches no site.
- **apvm recommends it itself** (`--json`: notice `container_advice`; `wp install`: also `advice: …` in the run
  log), once per build at most, for the first of: untrusted code (`Safer: add --container. The scripts then
  run in a container and …`: in the question, after the refusal without a terminal, before the
  commands with `--trust-fork`); another PHP (`To build with PHP 7.4, add --container (docker is ready).`);
  Windows (`On Windows, building in a container is recommended: add --container …`; WP Rocket: `On Windows
  apvm packages wp-rocket in another way than on macOS and Linux, so building in a container is recommended:
  add --container …`). Imagify cannot be built on Windows itself: after that error `Add --container
  (docker is ready).` For untrusted `backwpup` code it adds `They also get the 3 private libraries …`. Without a
  usable engine: `add --container (docker is installed, but gave no usable answer in time: check that it
  runs)`, `install Docker, or Podman 4.0 or later, and add --container`, or, for an engine chosen in
  `container-engine`, `install podman 4.0 or later, or choose no engine (apvm config unset
  container-engine), and add --container`; if `docker` works with another engine, `… let docker work with
  Docker (DOCKER_HOST, docker context) …`. The look (1 s at most) asks the engine the settings name,
  also a remote one. Of `backwpup` the advice can fail when followed: a token that cannot read the
  private libraries, versions before 4.1.1. Never with `--no-container`, inside a container, or with an unknown
  `container-engine`. It stops nothing: follow it by running the command again with `--container`.
- A remote engine gets the sources: with `--verbose` the phase names it (`Preparing the container (podman at
  ssh://…, PHP 7.4)`; `podman, remote, address unknown` when it does not tell for sure).
- Ctrl-C or a kill ends the container, but leaves the build's folder in the temporary directory
  (`<plugin>-…`: the checkout, maybe the private libraries; on Unix only its owner can read it), as
  without a container: delete it.
- An older apvm (< 3.10) ignores config `container` and drops it at its `config set`/`unset`.

**Identical builds** (same plugin, version, commit and variants) at the same
time run once, across processes: the others wait (`Waiting for another build of
…`; a line only with `--verbose`) and take the result from the cache (`Source:
all from cache`; `--json`: `origin` is `cache`). So starting the same build
twice is safe and cheap. If the other build fails, a waiting one takes over.
The wait counts for `--timeout` and takes at most a quarter of it, or
`--step-timeout` if shorter (15 min by default; in `wp install`,
`--build-timeout` and `--build-step-timeout`); then it prints `⚠ another build
of … is still running after 15 min; building it here too` (`--json`: a `build`
notice) and builds. So a build that needs more than three quarters of its limit
can time out after a full wait: raise `--timeout`, or use `--no-cache`, which
never waits. Also for `--warm-cache` and
`apvm wp install`; not for `--no-cache`, builds that are never cached, nor
between several users sharing one cache.

The header's `Reference:` line shows what the ref resolved to, e.g.
`PR #123 (branch: feature/x) @ abc1234`; a PR from a fork shows the fork's
`owner:branch`: `PR #1177 (fork: mauroTabsSpaces:develop) @ a219de9`.
A PR whose head repository belongs to the registry repository's owner
(`wp-media`; exact login, case ignored: `wp-media-x` doesn't match), e.g. a
GitHub Security Advisory temporary fork's PR or another `wp-media` repository,
is trusted: it builds without asking, with credential variables, and is
cached like a same-repo PR (its `Reference:` line still says `fork:`, and it is
still pinned to its resolved head). Any other fork PR, or one whose head
repository was deleted, is untrusted:
an untrusted fork PR build asks first, even when cached, before anything is cloned or run:
building it runs the fork's own npm/composer scripts with your permissions (with
`--container`: away from your files and keys, and the question says so).
apvm prints `⚠  PR #N comes from a fork (owner/repo), not from <owner/repo>.`,
what that means and the commit, then `Build it? [y/N]` (default No; only `y`
or `yes` builds; on Unix, keys typed before any code-trust question (fork,
`--repo`, `--from-repo`) is shown are discarded, so a `y` typed ahead never
answers it). A yes approves that commit for this run only: if the PR
moved meanwhile, `PR #N changed since you approved it (abc1234 → def5678);
run the command again`. Without a terminal (stdin or stderr redirected) it fails with `PR #N is from a
fork; re-run with --trust-fork to build it`; `--trust-fork` builds without
asking. An approved untrusted fork build runs without credential variables and is
never stored in the cache (a cached build of its commit is still served).
`--warm-cache` of an untrusted fork PR is therefore refused before any question, whatever
the cache holds: `Cache error: PR #N comes from a fork (owner:branch) not owned by
the registry owner; such builds are never cached, so there is nothing to warm:
build it instead`.
`apvm wp install <PLUGIN> <GIT_REF>` asks the same question, once the plan is
confirmed and before any site is changed (`--dry-run` never asks), or takes
`--trust-fork`; `-y` answers the plan's question, never this one. Declined or
no terminal: it fails with `not_approved`, nothing changed (with `--json` the
question goes to stderr). The run log records `build approved: commit <sha7>` before that
code runs.

Every PR (fork or not; open, closed or merged; branch deleted or not) is built
from GitHub's `refs/pull/<N>/head`, at the head commit resolved before cloning,
and HEAD is verified after checkout. A same-repo PR pushed to since it was
resolved builds its new head with a warning (`PR #N moved since it was
resolved; building its current head <sha>`); any fork PR (trusted or not) fails instead (`PR #N:
the fetched refs/pull/N/head doesn't contain resolved commit <sha> (the PR was
pushed to, or GitHub hasn't updated the ref yet); …`): only the resolved commit
is ever built.

**Local repository builds (`--repo <DIR>`).** `<GIT_REF>` is resolved in the
clone (`HEAD`, `HEAD~2`, branch, tag, SHA, `origin/x`; `pr:`/`release:`
refused, see [references/git-refs.md](references/git-refs.md#local-repository-refs---repo)).
The clone is only read (the build runs in a private temp clone, no token) and
must hold the plugin. Output: `Reference: branch 'feature-x' @ abc1234 (local:
/src/wp-rocket[, + uncommitted changes])`, `Build complete: … (local: …)`,
`Source: not cached (local build)`: local builds are never cached.
`--uncommitted` warns `⚠ Building with uncommitted changes: N modified (P MB
patch), M untracked files (U MB); …`; untracked symlinks, nested repos and
changed submodules are skipped (warning), and so are files named
`*-licensed-*.zip` or `.apvm-licensed-*.tmp` (any case, any folder, staged too):
they hold a license key (a committed one is built as committed, warning if it
changed; a renamed or unpacked one is packed); symlinks resolving outside the
repository refuse the build, **committed ones included**; assume-unchanged /
skip-worktree files are built as committed (warning); only committed
`.gitattributes` rules apply to line endings.
**Trust:** a clone with no `origin`, an `origin` (after `insteadOf`) that is
not a `github.com/<owner>/*` repository (any repository of the registry owner,
e.g. `wp-media`, in any URL form, is trusted), or a local branch at the built
commit tracking a PR ref (even in an owner's repository) or a remote that is not
such a repository (for `gh pr checkout` of a
fork PR, which applies depends on the PR: if the fork is already a remote or
the PR allows edits by maintainers, gh tracks the fork's remote, otherwise
`refs/pull/N/head`; both ask) asks
`⚠  <root> is not a repository of <owner> on github.com (origin: <url>).` … `Build it? [y/N]`
(per reason: `has no 'origin' remote`, `has branch 'x' checked out from PR #N,
which may come from a fork`, `has branch 'x' tracking remote 'r' (<url>), which
is not a repository of <owner> on github.com`) before anything is cloned or run; a yes approves that
commit (with `--uncommitted`: `HEAD`) for this run only (a ref moved meanwhile,
even to a trusted commit: `… changed since you approved it`); non-interactive: refused
unless `--trust-fork`; approved builds run without credential variables. Not
detected (heuristic): fork code fetched without tracking, merged into another
branch, checked out detached, or an older commit of a PR branch.
**Other GitHub repositories (`--from-repo <OWNER/REPO>`).** Builds the
plugin from another github.com repository (only `OWNER/REPO`: no URL or
host; a trailing `.git` is dropped; invalid input is a clap error, exit 2).
`<GIT_REF>` (`pr:N`, branch, tag, commit; a bare number is PR first, then
branch) resolves **in that repository** (its PR numbers are its own); a
`release:` ref is refused before any network call (`… is a release: a build
from another repository (<o/r>) can't download prebuilt release assets; …`),
and a bare version (`5.6.8`) is a tag/branch there, never a release. Output:
`Looking up repository <o/r>`, `Reference: PR #3 (…) @ abc1234 (repo:
<o/r as typed>)`, `Build complete: … (repo: <o/r canonical>)`, `Source: not
cached (other repository)`. Every checkout is pinned to the resolved commit
(a ref pushed to meanwhile fails, never builds the new tip). The token goes to
git only when GitHub says the repository is private; a private one needs a
token that can read it (else `Repository '<o/r>' was not found on GitHub: …`,
`invalid_input` in `wp install`). **Trust:** a repository owned by the
registry repository's owner (`wp-media`; decided from GitHub's canonical
name) is trusted, no question (a PR in it whose head is another owner's
still asks, as a fork PR); any other owner's asks first, before anything is
cloned or run: `⚠  This build uses code from <o/r>, not from
<registry o/r>.` … `Commit: <sha7>` `Build it? [y/N]` (one yes also covers
a fork PR inside it: same commit); declined: `Code from <o/r> was not
approved; nothing was built (--trust-fork builds it without asking)`; no
terminal: `Repository <o/r> is not <registry>'s own code; re-run with
--trust-fork to build it`; moved after the yes: `Repository <o/r> changed
since you approved it (abc1234 → def5678); run the command again`. Approved
builds run without credential variables. The registry repository itself is
refused (`… drop --from-repo to build from it`); a checkout missing the
plugin's files: `Repository '<o/r>' is not a <plugin> repository: …`.
Advisory forks: see [references/git-refs.md](references/git-refs.md#other-github-repositories---from-repo).
Code on a non-GitHub remote: clone it yourself and build the clone with
`--repo` ([recipe](references/git-refs.md#building-from-other-sources)), or
install it on sites with `apvm wp install … --repo`.

#### WP Rocket with its license (`--license`)

```sh
apvm license add reseller --email qa@example.test    # once; the user types the key
apvm build wp-rocket pr:12 ./out --license reseller  # ./out/wp-rocket-<version>-licensed-reseller.zip
```

- The zip's `licence-data.php` gets the license's key and email. **It holds the
  key: never share, commit or upload it, nor print that file.** It is `0600`
  (Linux, macOS), and apvm warns on stderr: `Warning: The zip holds the key of
  license 'reseller': do not share it.` (`--json`: notice `license_in_zip`). The
  header and the summary say `License: reseller`. Email and key are not shown.
- Every source works (`--repo`, `--from-repo`, forks, `--no-cache`). The cache holds the
  build without the license, so any license, or none, reuses it. An `[OUTPUT]`
  inside the cache directory is refused.
- An unknown name is refused before anything is built and not repeated (it may be the
  key). So is any other value that contains the key of **any** stored license, in any
  case (plugin, reference, output, `--ver`, `--variants`, `--repo`, `--from-repo`): it
  would end up in output, file names and the cache. When arguments are refused, what
  stands next to `--license` or `--no-license` is not repeated either (`invalid value '…'
  for '--timeout <SECS>'`). Without a license, apvm can't know a key and shows it like any text.
- **The default license** ([`apvm license default`](#apvm-license-subcmd)), if the user has
  one, goes into the zip **without `--license`**, only when stdin, stdout and stderr are all terminals and never with `--json`: `Note: No
  --license given: the default license 'reseller' is used; --no-license leaves it out.`
  comes first, then all is as with `--license`. One that can't be used stops the build,
  after `Note: No --license given: a default license, if one is set, can't be used;
  --no-license builds without one.` Not used (pipe, redirection, no terminal, `--json`): `Note: The default
  license is used only when stdin, stdout and stderr are all terminals: …` / `Note: The
  default license is not used with --json: …` (notice `default_license_not_used`).
  **You may have a terminal: for `wp-rocket` pass `--no-license`, unless the user wants the
  key in the zip, then `--license <NAME>`; never set a default unasked.** The same for
  scripts you write: one started by hand in a terminal may use the default.
- **In a clone:** the zip is left out of later `--repo … --uncommitted` builds by its
  name only; renamed, unpacked or committed, it is packed. Better deliver elsewhere.
- **On a site:** constants in `wp-config.php` (`WP_ROCKET_KEY`, `WP_ROCKET_EMAIL`)
  win over the file. WP Rocket checks the key on the first admin page after an install or
  a version change, then deletes the file (not on multisite). Over the **same version**
  (`--force`, often a PR's build) it does not: a site without a license, or with one of
  another email, is unlicensed until WP Rocket's settings are saved. A new version with
  the same email keeps the old key. To avoid all of it, reinstall (`apvm wp install …
  --if-installed reinstall`: deletes WP Rocket's data, on a multisite one site's only).
  All cases: [sites.md](references/sites.md#apvm-wp-install--install-plugin-zips-and-apvm-builds).
- **To install it:** `apvm wp install … wp-rocket <GIT_REF> --license <NAME>`, not `--zip`
  with the built zip: that run log records the zip's SHA-256, from which someone with the
  same build and the email could guess the key.
- **From Node.js:** `license: '<NAME>'` in `build()` and `installBuild()`.

After a build you get: `Build complete: ...`, `Commit: <short>`, `Version: ...`,
`License: <name>` with `--license`, a per-artifact provenance line (`built` /
`cache` / `downloaded`), and a `Source:` summary (`all built` / `all from cache` /
`1 built, 2 from cache` / `not cached (local build)` / `not cached (other
repository)` / ...).

git and the build tools (npm, composer, gulp) run non-interactively: their
output is captured and their stdin is closed, so a tool that would ask a
question takes its default or fails instead of waiting.

**The system's PHP:** when Composer runs with another PHP than the plugin's lowest
one (`Requires PHP` of its main file at the commit built; major and minor), a build
or warm warns once on stderr before its commands and goes on (exit code
unchanged; `--json`: notice `php_differs`; `wp install`: also `advice: …` in the run
log):

```text
⚠ This system builds with PHP 8.3, and wp-rocket supports PHP 7.4 or later: Composer may pick libraries that need the newer PHP, and then the plugin fails on sites with an older one.
⚠ This system builds with PHP 7.4, but wp-rocket needs PHP 8.0 or later at this commit: the build may fail, or the zip may lack what it needs.
⚠ wp-rocket supports PHP 7.4 or later, but its composer.json makes Composer pick libraries for PHP 8.2: the plugin may fail on sites with an older one.
```

The third is for a plugin whose `composer.json` names a PHP above its lowest one for
Composer to pick libraries for (`config.platform.php`); building with an older PHP
does not help then. One that names its lowest PHP or an older one (BackWPup) gets no
warning about a newer PHP. Never for the cache, a release download, a plugin without
that header, or when neither `composer --version` nor `php --version` tells its PHP within 10 s. The
zip *may* need the newer PHP: check it on a site with the lowest one, or (first two texts)
build with that PHP, which `--container` does: a line after the warning
[recommends it](#in-a-container---container).

**Git reference formats are extensive** — see
[references/git-refs.md](references/git-refs.md) for the full guide
(auto-detection, explicit prefixes, `tag:latest-stable`, `release:previous-latest`,
etc).

Examples:

```sh
# Branch build (BackWPup: version defaults to 9.99.99 without -v)
apvm build backwpup develop
apvm build backwpup develop -v 5.1.0

# PR build
apvm build backwpup 123 -v 5.1.0
apvm build backwpup "#123" -v 5.1.0        # '#' is stripped

# Tag / commit
apvm build backwpup tag:v5.0.0 -v 5.1.0
apvm build backwpup abc1234 -v 5.1.0

# GitHub Release (downloads pre-built assets, no build tools required)
apvm build backwpup release:5.6.8
apvm build backwpup release:latest-stable

# Special keyword refs
apvm build backwpup tag:latest-stable -v 5.1.0
apvm build backwpup tag:previous-stable -v 5.1.0
apvm build imagify tag:latest-stable

# Source-versioned plugins (WP Rocket, Imagify): version auto-detected
apvm build imagify develop
apvm build imagify tag:v2.3.0

# Specific variants / output dir / warm-cache
apvm build backwpup 123 -v 5.1.0 --variants free,pro-en
apvm build backwpup 123 -v 5.1.0 ./dist
apvm build backwpup 123 --warm-cache -v 5.1.0

# Local clone (never cached); with uncommitted changes (ref must be HEAD)
apvm build wp-rocket HEAD ./out --repo ~/src/wp-rocket --no-license
apvm build backwpup HEAD --repo . --uncommitted

# A slow build: 2 h for a step, 3 h in all (seconds)
apvm build backwpup 123 --step-timeout 7200 --timeout 10800

# In a container; as the default, and once without
apvm build imagify pr:12 ./out --container
apvm config set container true
apvm build imagify develop --no-container

# Another GitHub repository (never cached; another owner's asks first)
apvm build wp-rocket pr:3 ./out --from-repo <owner>/<repo> --no-license

# Verbose
apvm --verbose build backwpup 123 -v 5.1.0
```

---

### `apvm list`

Print registered plugins sorted by name:

```
Available plugins:

  backwpup       wp-media/backwpup-pro (private)
  imagify        wp-media/imagify-plugin (public)
  wp-rocket      wp-media/wp-rocket (public)
```

No arguments and no flags of its own.

---

### `apvm info <PLUGIN>`

Show repo, branch, visibility, the WordPress plugin slug(s) the builds install
to, version requirement, variants (each with its slug and, when variants share
a slug, the marker that tells them apart), plugin family traits, and tool deps:

```
Plugin: backwpup
  Repository:  https://github.com/wp-media/backwpup-pro.git
  GitHub:      wp-media/backwpup-pro
  Branch:      develop
  Private:     yes (requires GITHUB_TOKEN)
  Slugs:       backwpup, backwpup-pro

Version:
  Requirement: Required (must be provided via --ver)
  Default:     9.99.99

Variants:
  free         Free           BackWPup Free version
               Slug:    backwpup
  pro-de       Pro (German)   BackWPup Pro German version
               Slug:    backwpup-pro
               Marker:  inc/Pro/License/License.php contains "https://backwpup.de/"
  pro-en       Pro (English)  BackWPup Pro English version
               Slug:    backwpup-pro
               Marker:  inc/Pro/License/License.php contains "https://backwpup.com/"
  Default:     free, pro-en

Family:
  Conflicts:   yes (when several are active, only one runs per request)
  Shared data: yes (each one's uninstall removes data the others use)

Tool dependencies:
  npm          (required)
  composer     (required)
  gulp         (required, auto-install: npm install --global gulp-cli)
```

`Version` is one of `Required` / `Embedded` / `Optional`:

- **Required** — the build needs a version parameter (BackWPup: `gulp --packageVersion`).
  Omitting `--ver` uses the plugin's `Default` (BackWPup: `9.99.99`); it errors only
  for a plugin without one (none currently).
  Note: `apvm info` still prints "must be provided via --ver" for BackWPup; that
  label is outdated, the `Default` is what a build actually uses.
- **Embedded** — version lives only in source; `--ver` is ignored with a warning (no current plugin).
- **Optional** — version is auto-detected from source; passing `--ver` rewrites
  it into the plugin's source so the built artifact actually carries it (WP Rocket, Imagify).

Plugin identity lines (what a build installs on a WordPress site):

- **`Slug:` / `Slugs:`** (plugin block) — the plugin directory name(s) under
  `wp-content/plugins`, i.e. the zip's root folder. Single-output plugins show
  one `Slug:` (`wp-rocket`, `imagify`) and no per-variant lines.
- **Per variant `Slug:`** — where that variant installs. BackWPup `free` →
  `backwpup`; `pro-de` and `pro-en` → `backwpup-pro` (so the two pro variants
  can never be installed side by side).
- **`Marker:`** — only for variants sharing a slug: a file inside the plugin
  and a fixed text only that variant contains. The pro-de and pro-en builds
  differ only in the license-server URL in `inc/Pro/License/License.php`.
- **`Family:`** — only for projects with several slugs (BackWPup).
  `Conflicts: yes` = both main files bail out once one edition is loaded, so
  with both active only one runs. `Shared data: yes` = each edition's
  uninstall routine drops the tables/options both use (BackWPup skips that
  cleanup while the other edition is active).

---

### `apvm cache <SUBCMD>`

Inspect and maintain the artifact cache. Works **even when caching is turned
off** (`apvm config set cache false`) — operates directly on the cache dir.

A directory is a cache only if it holds the cache database. A missing or empty
directory prints `Cache is empty — nothing has been cached yet.` and is never
written to. apvm only creates a cache in a missing or *vacant* directory
(nothing but `.DS_Store` / `Thumbs.db` / `desktop.ini`), and a directory with
store-shaped data but no `.apvm.lock` (the file every cache gets before its
first build) is someone else's, whatever its `apvm.db` holds: both are
refused, so `gc` can never delete data apvm did not create. A refused command
leaves the directory untouched. Invalid flags fail even when no cache exists
yet.

| Subcommand | Purpose                                                                                |
|------------|----------------------------------------------------------------------------------------|
| `info`     | Usage totals + per-project breakdown                                                   |
| `clean`    | Remove entries by age / project / kind (supports `--dry-run`)                          |
| `gc`       | Remove what `verify` reports at the same depth: records whose files are missing or the wrong size, or whose record is invalid (the bad files deleted; `--checksum` also catches same-size corruption), plus orphan dirs, stale temp files and (not reported) build lock files unused for a week. The next build re-caches what was removed. Files it cannot read are kept and listed on stderr (exit 0). Removes only what apvm created; never follows symlinks |
| `verify`   | Check integrity (presence + size; `--checksum` re-hashes). **Exits non-zero on issues** so CI can gate on cache health; the hint names the `gc` that removes them (`gc --checksum` for checksum mismatches) |
| `repair`   | Reset a corrupt DB in place (including one that only SQLite's full integrity check finds damaged) or clear an unreadable one (a copy of either kept as `apvm.db.corrupt-<ts>`), or rebuild a missing / empty / half-repaired one; then re-index builds from disk (build output only — never hidden or OS metadata files). Never renames the DB; crash-safe (an interrupted repair leaves the cache "needs repair", never half-indexed — run it again). Refuses, changing nothing, while another process holds open a DB file it can no longer read (only a running build does: idle apvm instances hold no handle) |
| `clear`    | Remove everything (prompts unless `-y`/`--yes`; a corrupt cache errors before prompting; one whose rows cannot be read back is still cleared) |

#### `apvm cache clean` flags

| Flag                       | Notes                                                                  |
|----------------------------|------------------------------------------------------------------------|
| `--older-than <DURATION>`  | `30d`, `12h`, `2w`, `45m` (units: `m`, `h`, `d`, `w`). Recently-used entries are kept — last-use is refreshed on every cache hit |
| `--project <NAME>`         | Restrict to one project                                                |
| `--dry-run`                | Report what would be removed, do not delete                            |
| `--builds` / `--releases`  | Scope to builds only / release downloads only (**mutually exclusive**) |

#### `apvm cache gc` / `verify` flag

| Flag         | Notes                                                                   |
|--------------|-------------------------------------------------------------------------|
| `--checksum` | Re-hash every file (slowest, most thorough). Without it, only presence and size are checked — same-size corruption is still served as a cache hit until `gc --checksum` removes it |

```sh
apvm cache info
apvm cache clean --dry-run
apvm cache clean --older-than 30d
apvm cache clean --project backwpup --builds
apvm cache verify
apvm cache verify --checksum
apvm cache gc
apvm cache gc --checksum
apvm cache repair
apvm cache clear -y
```

`gc` output (failures, if any, go to stderr as `  Left N item(s) in place:`):

```text
Cache garbage collection complete:
  Dropped stale records: 1 build(s), 0 release(s)
  Dropped 2 damaged file record(s) (1 B deleted)
  Removed 1 orphan director(ies) (0 B)
  Swept 0 stale temp file(s)
```

A build whose every file was dropped loses its record, and its directory is
then removed as an orphan — hence `0 B` there when the damaged files were
already deleted.

---

### `apvm config [SUBCMD]`

Manages `~/.apvm/config.json`. **No subcommand** prints all settings with
their source (`(default)` / `(from config file)`).

| Subcommand        | Description                                              |
|-------------------|----------------------------------------------------------|
| `get <KEY>`       | Print one value (or `<default> (default)` when unset)    |
| `set <KEY> <VAL>` | Set a value (sanitized before storage)                   |
| `unset <KEY>`     | Remove the override, revert to default. The last one also deletes the file, unless it is a symlink: then its target is left as `{}` |
| `path`            | Print the config file path (and whether it exists)        |

#### Config keys

| Key         | Type    | Default          | Notes                                                                                       |
|-------------|---------|------------------|---------------------------------------------------------------------------------------------|
| `token`     | string  | _(not set)_      | GitHub PAT. Sanitized; known prefixes accepted (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`). Unrecognized prefixes warn but are saved; a token that cannot be sent (inner line break, control or non-ASCII character) is refused. |
| `cache-dir` | path    | `~/.apvm/cache`  | Absolute path, `~` expanded. Overridden by `APVM_CACHE_DIR`.                                |
| `cache`     | bool    | `true`           | Master switch. `true`/`false` (also `1`/`0`, `yes`/`no`, `on`/`off`, case-insensitive). Anything else rejected. |
| `container` | bool    | `false`          | `true`: `apvm build` and `apvm wp install` build [in a container](#in-a-container---container) unless `--no-container`. Values as `cache`. |
| `container-engine` | `docker`/`podman` | _(not set)_ | The only engine to use, for builds and `apvm container`. Not set: Docker, or Podman if Docker cannot be used. Anything else rejected. |

#### Token sanitization on display

The CLI masks the token in `apvm config` output:

- `<=8 chars` → `***`
- Known prefix + `<8` secret → `ghp_***` (no suffix)
- Known prefix + `>=8` secret → `ghp_***...last4`
- No prefix + `>=8` chars → `***...last4`

```sh
apvm config                              # show all settings
apvm config path
apvm config get token
apvm config set token ghp_xxxxxxxxxxxx
apvm config set cache-dir /path/to/cache
apvm config set cache false
apvm config set container true
apvm config unset token
```

---

### `apvm container [status|clean]`

The images apvm makes in Docker or Podman for builds
[in a container](#in-a-container---container), and leftover containers.

| Subcommand | Does |
| ---------- | ---- |
| `status` (default) | Engine (`Container engine: docker (ready)`), its context and address, apvm's images with size and date, leftover containers and volumes. Makes nothing. **Exit 0 also without a usable engine**, then with the reason; exit 1 only for a config file that cannot be read or names another `container-engine` (`clean` too) |
| `clean [--dry-run]` | Removes all of apvm's images (other apvm versions' too), leftover containers and volumes, without asking, and names each. No usable engine: exit 1, `container_unavailable` |

- Engine: config `container-engine`; else Docker, or Podman if Docker is missing or cannot be used.
  Only that one is looked at (for the other: set `container-engine`, then run it again);
  `Note: podman is installed too; …` names the other; `Note: docker is installed too, but cannot be
  used; …` has the reason below it (`--json`: `other_problem`). Not used when apvm runs in a container.
  `Address:` may be another machine (no user shown): `clean` removes there. `Address: unknown, it may be
  another machine's`: a remote Podman that does not tell for sure where it is.
  Never used: a Podman before 4.0, and a `docker` that works with another engine, such as Podman's
  service (`DOCKER_HOST`, Podman Desktop's Docker compatibility): then Podman's own program is, if installed.
- `Left N item(s) in place:` lists what stays, with the reason: a running apvm's container, an
  image in use (by any container) and its base, what may just be being made (under 10 minutes
  old), what the engine did not remove (a volume too). Run `clean` again later. This is no failure (exit 0).
- `(0 B freed)` and `an image of yours has it too: removing it frees nothing`: the user's own tag,
  or an image built on it, keeps the space.
- The user's containers, volumes, build cache and images stay, also what they built `FROM` apvm's, but for
  a pinned `alpine`/`php` pulled by its digest, without a tag and a container: tag it to keep it. Do not use `docker image prune` or `docker system prune` for apvm's images.

```sh
apvm container status
apvm container clean --dry-run
apvm container clean
```

---

### `apvm license <SUBCMD>`

Stores **WP Rocket licenses** (a name, the purchase's email, the key) in one
private file, `~/.apvm/licenses.json` or `APVM_LICENSES`. `apvm build wp-rocket …
--license <NAME>` [puts one into the zip](#wp-rocket-with-its-license---license),
`apvm wp install … --license <NAME>` into the plugin it installs. The key is never printed, not even masked, and there is
no option that takes it.

| Subcommand | Description |
|---|---|
| `add <NAME> [--email <EMAIL>] [--key-stdin] [--replace]` | Store a license. Asks for what is missing; the key is not shown while typed |
| `edit <NAME> [--email <EMAIL>] [--name <NEW_NAME>] [--new-key] [--key-stdin]` | Change what is given (at least one, else exit 2), keep the rest. `--new-key` asks for a new key without showing it |
| `list` | Names and emails, `Default: <name>` if one is the default, then `File: <path>` |
| `show <NAME>` | Email and file of one, `key  stored, never shown`, `default  yes`/`no`/`unknown`; exit 1 when it is not stored |
| `remove <NAME> [-y\|--yes]` | Remove one (asks first; the last one also deletes the file) |
| `default [<NAME>\|--unset]` | The license `apvm build wp-rocket` uses without `--license`, on a terminal only: show it (exit 0 also for none), set it to a stored one, clear it |

- `<NAME>` is the user's **own label**, to tell licenses apart (`reseller`); it is
  not a type of license. 1 to 64 of `a-z 0-9 . _ -`, starting with a letter or
  digit, not containing the key.
- **Key:** exactly 8 of `A-Z a-z 0-9 _ -`. Asked for when stdin and stderr are
  terminals; else `--key-stdin` reads it from a pipe, one line, and `--email` is
  required.
- `add --replace` replaces the license of that name; without it a taken name is refused.
- `edit` says what changed: `Updated license 'reseller': email, key.`, renamed `Updated
  license 'agency' (was 'reseller'): name.`, or `License 'reseller' is unchanged.` (exit 0,
  nothing written). It never replaces another license: a taken `--name` is refused, and so
  is one that contains a stored key.
- **The default** counts only [for builds at a terminal](#wp-rocket-with-its-license---license),
  never for `wp install` or Node.js. **Set one only when the user asks for it**, and tell
  them what the command says: that zip holds the key, and scripts they start by hand need
  `--no-license`. `'reseller' (qa@example.test) is now the default license.` (or `… is the
  default license already.`), `Default license: 'reseller' (…)`, `No default license. Set
  one: apvm license default <NAME>`; `--unset`: `There is no default license now.` / `There
  was no default license.`
- The default follows a rename (`It stays the default license.`) and `add --replace`.
  Removing it clears it: `Remove license 'reseller' (…), the default license?`, `Removed
  license 'reseller'. It was the default license; there is none now.` No other command sets one.
- **A default that can't be used** is an error of `default`; the others go on, with `warn  the
  default license cannot be used: …`, or, when their change dropped one whose license is
  gone, `warn  the default license was not stored any more, so there is none now` (`--json`:
  notice `default_license_unusable`).
- **Never ask the user for the key, nor put one in a command:** let them run
  `apvm license add <NAME>`, or `apvm license edit <NAME> --new-key`, in their own terminal.
- The file must be a regular file only its owner can use: a symbolic link, one that
  others can read, or a broken one is refused, never repaired. **Containers, WSL:**
  a mounted folder may have no file modes (`/mnt/c`) or belong to another user; set
  `APVM_LICENSES` to a file elsewhere, e.g. in a folder of the container's own user.
- What is typed to `apvm license` is not quoted in errors: it may be the key. A tip
  says so, and how the key is given.
- At the key's prompt Ctrl-C ends apvm as usual; Ctrl-Z does not suspend it, but makes
  the key an invalid one. If apvm is killed there from elsewhere (SIGTERM, SIGHUP), the
  terminal may not show what is typed: `stty sane`.
- `edit` and `remove` are refused when the license changed during the question; `remove -y`
  asks nothing.

```sh
apvm license add reseller --email qa@example.test             # asks for the key
apvm license add reseller --email qa@example.test --key-stdin < key.txt
apvm license edit reseller --email new@example.test           # the key stays
apvm license edit reseller --name agency
apvm license list
apvm license show agency
apvm license remove agency
apvm license default reseller                                 # when the user asks for it
apvm license default                                          # which one is it?
apvm license default --unset
```

---

### `apvm server <SUBCMD>`

Manages the SSH **servers** of the site inventory (`~/.apvm/inventory.json`,
or `APVM_INVENTORY`) and the SSH **defaults** every server inherits. Only
`test` and `add` connect (system OpenSSH, read-only: they log in and run `id`
and `command -v`); the other subcommands edit the file only. Full reference
(every flag and rule, output, error codes and remedies):
[references/sites.md](references/sites.md).

SSH flags (shared by `defaults`, `add`, `edit`): `[--user] [--port] [--key]
[--connect-timeout] [--jump] [--known-hosts] [--ssh-config] [--multiplex |
--no-multiplex]`.

| Subcommand | Arguments |
|------------|-----------|
| `defaults` | `[SSH flags] [--ssh-binary] [--unset <FIELD>]…` — no change flags = show; `--key` is the one main key |
| `add <ID>` | `--host <HOST> [SSH flags] [--name] [--notes] [--no-test \| --trust-new-host-key]` — tests SSH first (see below) |
| `edit <ID>` | `[--host <HOST>] [SSH flags] [--name] [--notes]` + `[--unset <FIELD>]…` (at least one change; `<FIELD>` is the flag's name, e.g. `--unset key,jump`); never connects |
| `list` / `show <ID>` | `show` prints the effective (merged) SSH settings and where each comes from |
| `remove <ID>` | `[--cascade] [-y\|--yes]` — refused while sites use it unless `--cascade`; asks first, and **needs `-y` when stdin is not a terminal** |
| `test <ID>…` | `[--trust-new-host-key]` — logs in to each server (repeats once, up to 4 at a time) and shows the login user, its groups, and where `sudo`, `runuser`, a checksum tool and `wp` are; exit 1 if any failed |

- **Connection tests** (`test`, and `add` unless `--no-test`): host keys are
  checked strictly. An unknown key fails with `ssh_host_key_unknown`: check
  its fingerprint, then rerun with `--trust-new-host-key` (records it in the
  known_hosts file). A changed key (`ssh_host_key_changed`) is never
  trusted: apvm prints the `ssh-keygen -R '<name>'` to run once the new key
  is confirmed (never for a revoked key). Each failure shows
  `✗ <code>: <message>` and remedies (codes in
  [references/sites.md](references/sites.md)). When `add`'s test fails it
  asks `The test failed (<code>). Save server '<id>' anyway? [y/N]`; without
  a terminal (or on "no") nothing is saved and it exits 1 (`… was not added:
  its test failed (<code>) …`): pass `--no-test` to save without testing.
- Every change is one locked, atomic edit: concurrent apvm processes never
  lose each other's edits; a refused change writes nothing.
- Refused input exits 1 and names the flag (`--port: must be between 1 and
  65535`); an empty value (`--notes ""`) is refused with `to clear it:
  --unset notes`. An invalid inventory file is never rewritten (fix it by
  hand); one written by a newer apvm is read-only.
- A relative `--key`/`--known-hosts`/`--ssh-config`/`--ssh-binary` path is
  saved with a `warn` line (resolved from wherever apvm later runs): prefer
  absolute or `~/` paths.

```sh
apvm server defaults --user deploy --key ~/.ssh/id_ed25519
apvm server add eu-1 --host 203.0.113.10 --user ubuntu      # tests SSH first
apvm server add eu-2 --host 198.51.100.7 --no-test          # save without connecting
apvm server test eu-1 --trust-new-host-key                   # after checking the fingerprint
apvm server test eu-1 eu-2 --json
apvm server edit eu-1 --port 2222 --unset name
apvm server list --json
apvm server show eu-1
apvm server remove eu-1 --cascade -y
```

---

### `apvm site <SUBCMD>`

Manages the **WordPress sites** of the site inventory: which server each is
on, its WordPress root, and how apvm will work on it (WP-CLI command, who
WP-CLI runs as, who owns the plugin files). Only `test`, `add` and `unlock`
connect: `test`/`add` probe sites **read-only**; `unlock` removes a stuck
site lock; `remove` only edits the inventory: nothing on the server
changes. Full reference: [references/sites.md](references/sites.md);
server requirements, **sudoers recipes** (FTP-owned sites included), the
WordPress user, multisite and OPcache:
[setup](references/sites.md#setup--requirements-sudo-wordpress-user).

Site flags (shared by `add` and `edit`): `[--url <URL>] [--wp-cli "<CMD>"]
[--run-as auto|login|<USER>] [--owner auto|<USER>[:<GROUP>]]
[--ownership mirror|check|off] [--plugins-dir <PATH>]
[--allow-root] [--tmp-dir <PATH>] [--timeout <SECS>]
[--wp-user <LOGIN|EMAIL|ID> | --no-wp-user] [--name <TEXT>] [--notes <TEXT>]`.

| Subcommand | Arguments |
|------------|-----------|
| `add <ID>` | `--server <ID> --path <WP_ROOT> [site flags] [--group <ID>]… [--no-test \| --trust-new-host-key]` — `--group` adds it to existing groups (create them with `apvm group add`); probes the site first (see below) |
| `edit <ID>` | `[--server <ID>] [--path <WP_ROOT>] [site flags] [--group <ID>]… [--unset <FIELD>]…` (at least one change; `--group` only joins groups, never leaves one: `apvm group edit <GROUP> --remove <SITE>` does); never connects (`site test` checks the result) |
| `list` | `[--server <ID>]… [--group <ID>]…` — filters: any listed server **and** any listed group |
| `show <ID>` | the record, its groups, and the **effective** settings with where each comes from |
| `remove <ID>` | `[-y\|--yes]` — also leaves its groups; asks first, and **needs `-y` when stdin is not a terminal** |
| `test` | `[<ID>…] [-s\|--site <ID>]… [-g\|--group <ID>]… [--server <ID>]… [--all-sites] [--trust-new-host-key] [-j\|--jobs <N>]` — at least one target (a union, inventory order); probes each site read-only, `-j` at a time (default 4, max 32; at most 4 per server); exit 1 if any failed |
| `unlock <ID>` | `[-y\|--yes]` — shows the site lock's holder (`Site 'shop' is locked: held by 'qa@laptop' (uid 33, pid 42, 'activate') since …`), asks (`-y` needed without a terminal), then removes **only that lock** (by token, or a damaged one by its inodes, size and an age over a minute; as the identity); no lock → exit 0; an entry that is not the identity's lock directory → refused before asking; it and a lock replaced meanwhile → left alone, exit 1 (`site_locked`) |

- **The probe** (`test`, and `add` unless `--no-test`) logs in, reads the
  login user, walks to the plugins directory (owner, group, mode), picks
  who WP-CLI runs as (the directory's owner and group through `sudo -n -u
  U -g G`, `runuser`, or the login user), runs the exact WP-CLI command
  shape (`cli version`), reads WordPress's facts (version, PHP, multisite,
  `siteurl`, `DISALLOW_FILE_MODS`), resolves the **WordPress user** plugin
  changes will act as, and checks what the identity can write and the free
  space. Nothing is changed. A ready site prints `✓ ready` and those
  facts; a failure prints `✗ <code>: <message>` plus remedies (e.g. the
  sudoers line to add, `--plugins-dir`, `--wp-cli`, `--trust-new-host-key`,
  `ssh-keygen -R`). `add` asks `The test failed (<code>). Save site '<id>'
  anyway? [y/N]` when the probe fails; without a terminal (or on "no")
  nothing is saved, exit 1: pass `--no-test` to save without probing.
  Host keys follow the same rules as `apvm server test`.
- `--wp-cli` is one string split at spaces (and tabs): one program (`wp`, `/usr/local/bin/wp`)
  or a PHP interpreter with `-n`/`-q` and the absolute WP-CLI script
  (`"/usr/bin/php8.3 /opt/wp-cli.phar"`). Wrappers (`sudo wp`, `env …`) are
  refused; problems name the token (`--wp-cli[1]: …`, counted from 0).
- `root` (any letter case) as `--run-as` or in `--owner` needs
  `--allow-root`: the error says `'root' needs allow_root: true` and apvm adds
  `root needs --allow-root: pass it, or name another user in --run-as/--owner`.
  The keywords `auto`/`login` are lowercase; `--run-as Auto` or `LOGIN` is
  refused (`… in any letter case`), and so is `--owner Auto`. `login` is no
  keyword for `--owner`, so `--owner login`/`Login`/`LOGIN` name a user.
- **WordPress user** (`--wp-user`): who plugin changes act as in WordPress
  (WP-CLI `--user=<ID>`; reads never set one). Unset (default): apvm picks
  the lowest-ID administrator that may act on plugins (a super admin on
  multisite) on **every run**, never saved. `--wp-user <LOGIN|EMAIL|ID>`
  names one (checked by each probe: `wp_user_invalid` if unknown or not
  eligible); `--no-wp-user` stores `wp_user: false` = no user, on purpose.
  `--wp-user false` stores the **login** `false`; only `--no-wp-user` means
  none. `--unset wp-user` goes back to picking; `--wp-user ""` is refused
  (`to clear it: --unset wp-user`); both flags together is exit 2. `test`
  shows `WordPress user  admin (#1, picked)` / `ops (#7, wp_user)` /
  `none (wp_user: false)`, or `none` + the warning `wp_user_missing` (no
  eligible user: the test **passes**, but plugin changes will be blocked;
  remedies: `apvm site edit <ID> --wp-user <LOGIN|EMAIL|ID>` or
  `--no-wp-user`). `list`/`show` print `picked` when unset, `none` for
  `false`.
- Paths (`--path`, `--plugins-dir`, `--tmp-dir`) are on the server and must be
  absolute and canonical. Refused input names the flag; an empty value
  (`--url ""`) is refused with `to clear it: --unset url`.

```sh
apvm site add shop --server eu-1 --path /var/www/shop --url https://shop.example.com   # probes first
apvm site add legacy --server eu-1 --path /srv/legacy --wp-cli "/usr/bin/php8.3 /opt/wp-cli.phar" --run-as login
apvm site edit shop --owner ftpuser:www-data --ownership check --unset url
apvm site edit shop --wp-user ops@example.com   # or --no-wp-user, --unset wp-user
apvm site list --server eu-1 --json
apvm site show shop
apvm site test shop                       # one site
apvm site test -g qa --server eu-1 -j 8   # a group and a server's sites
apvm site test --all-sites --json
apvm site remove legacy -y
apvm site unlock shop                     # show the holder, ask, remove that lock
```

---

### `apvm group <SUBCMD>`

Manages **groups**: named lists of sites, so later commands can target
several sites at once (`--group qa`). It never connects to the sites (no
SSH); removing a group or taking a site out of one keeps the sites. Full
reference: [references/sites.md](references/sites.md).

| Subcommand | Arguments |
|------------|-----------|
| `add <ID>` | `[<SITE>…] [--notes <TEXT>]` — the sites must exist; a group may start empty |
| `edit <ID>` | `[--add <SITE>]… [--remove <SITE>]… [--notes <TEXT>] [--unset notes]` (at least one change) |
| `list` | each group with its site count and members |
| `show <ID>` | the group's sites (in order) and notes |
| `remove <ID>` | `[-y\|--yes]` — the sites stay; asks first, and **needs `-y` when stdin is not a terminal** |

- Sites are site ids, repeatable and comma-separated (`web shop,blog`,
  `--add a,b --add c`). Every named site must exist (`--remove` too): the
  first unknown one fails with `site '<id>' does not exist` and nothing is
  written. A repeat counts once; adding a member or removing a non-member
  changes nothing (`Group '<id>' is unchanged.`). Members keep their order;
  added ones go last.
- Naming one site in both `--add` and `--remove` is refused (`--add '<id>'
  and --remove '<id>' contradict each other: pass only one`).
- Removing a site (`apvm site remove`, `apvm server remove --cascade`) takes
  it out of every group in the same change; the groups stay, even empty.

```sh
apvm group add qa shop blog --notes "release candidates"
apvm group edit qa --add api --remove blog
apvm group list --json
apvm group show qa
apvm group remove qa -y
```

---

### `apvm wp <SUBCMD>`

Works on the **plugins of the inventory's sites** over SSH, as the site's
identity (see the probe under `apvm site`). Full reference:
[references/sites.md](references/sites.md#apvm-wp-list--plugins-on-sites),
[status queries](references/sites.md#apvm-wp-status--is-installed--is-active--assertions),
[activate / deactivate](references/sites.md#apvm-wp-activate--deactivate--change-plugins),
[uninstall / reset / delete](references/sites.md#apvm-wp-uninstall--reset--delete--remove-plugins),
[install](references/sites.md#apvm-wp-install--install-plugin-zips-and-apvm-builds),
[ownership](references/sites.md#apvm-wp-ownership--owner-group-and-group-bits),
[run](references/sites.md#apvm-wp-run--any-wp-cli-command).

| Subcommand | Arguments |
|------------|-----------|
| `list` | `TARGETS [<SLUG>… \| --project <NAME>] [--status active\|active-network\|inactive\|must-use\|dropin] [-j\|--jobs <N>]` — read-only: every plugin of each site (must-use plugins and drop-ins included), in WP-CLI's order |
| `status` | `TARGETS (<SLUG>… \| --project <NAME> \| --all [--exclude <SLUG>,…]) [--expect installed\|absent\|active\|active-network\|inactive] [--version <VERSION>] [--variant <VARIANT>] [--ownership] [-j\|--jobs <N>]` — read-only: one row per site × plugin, **absent ones included**; with `--expect`/`--version`/`--variant`/`--ownership` an assertion |
| `is-installed` | `TARGETS <SLUG>… [--quiet]` — `status --expect installed`; `--quiet` not with `--json` |
| `is-active` | `TARGETS <SLUG>… [--network] [--quiet]` — `status --expect active` (`active-network` with `--network`) |
| `install` | `TARGETS SOURCES [--if-installed fail\|skip\|replace\|reinstall \| --force] [--activate [--network] [--keep-siblings]] [--no-health-check] [--allow-file-mods] RUN`; SOURCES (at least one) = `[<PLUGIN> <GIT_REF> [--variants <V>,…] [-v\|--ver <VERSION>] [--no-cache] [--license <NAME> \| --no-license] [--repo <DIR> [--uncommitted] \| --from-repo <OWNER/REPO>] [--trust-fork] [--container \| --no-container] [--build-timeout <SECS>] [--build-step-timeout <SECS>]] [--zip <FILE>]…` — zips inspected locally, a build built once the plan is confirmed (or needs no confirmation) and some site acts, never with `--dry-run`; staged and verified, installed, owned like the plugins dir [→ activated + boot check] |
| `activate` | `TARGETS PLUGINS [--network] [--keep-siblings] [--no-health-check] RUN` — each plugin activated in its own WP-CLI process, verified, then a boot check |
| `deactivate` | `TARGETS PLUGINS [--no-load] RUN` — each verified; `--network` derived from the site |
| `uninstall` | `TARGETS PLUGINS [--allow-file-mods] RUN` — deactivate, then data + files (asks first) |
| `reset` | `TARGETS PLUGINS [--activate [--keep-siblings]] [--allow-file-mods] RUN` — deactivate, then data and translations; files kept (asks first) |
| `delete` | `TARGETS PLUGINS [--allow-file-mods] RUN` — deactivate, then files; data kept (asks first) |
| `ownership` | `TARGETS PLUGINS [--fix] RUN` — checks each plugin's files have the plugins directory's owner, group and group bits; `--fix` repairs as the site's identity (`chgrp`, `chmod g+…`), **never as root** |
| `run` | `TARGETS [--timeout <SECS>] [-y\|--yes] [-j\|--jobs <N>] [--lock-wait <SECS>] -- <WP-CLI ARGS>…` — one WP-CLI command per site, arguments verbatim, under the site lock |

**PLUGINS** = `<SLUG>… \| --project <NAME> \| --all [--exclude <SLUG>,…]`;
**RUN** = `[--dry-run] [-y\|--yes] [-j\|--jobs <N>] [--lock-wait <SECS>]`.

- **TARGETS** (at least one; repeatable, comma lists, a union in inventory
  order): `-s|--site <ID>`, `-g|--group <ID>`, `--server <ID>`,
  `--all-sites`. None is exit 2; an unknown id is exit 1 before connecting.
- **Filters:** `<SLUG>…` keeps what WP-CLI takes for each slug (`akismet`,
  `hello`, `backwpup-pro`); `--project backwpup` keeps `backwpup` and
  `backwpup-pro` (an unknown project names the known ones; not with
  slugs: exit 2); `--status` keeps exactly that status (`active` does not
  include `active-network`). A site with nothing to show prints
  `no plugins` / `no matching plugins`.
- **Variants:** BackWPup's NAME column ends with its variant: `(free)` for
  `backwpup`; `(pro-de)` / `(pro-en)` for `backwpup-pro`, told apart by
  `grep -F` of its license file on the site; `(pro-?)` when neither or
  both match, a check cannot tell (the file missing, unreadable or not a
  regular file, a refused sudo: also a warning), or apvm cannot single
  the plugin out in its `backwpup-pro/` folder.
- Per site: probe → `wp plugin list` (plugins skipped) → marker checks;
  `-j` sites at once (default 4, max 32; at most 4 per server); a site
  that cannot be reached is retried twice (after 1 s and 3 s). Progress
  goes to stderr (live on a terminal, `site: step` lines otherwise).
- **Output:** one table `SITE  PLUGIN  STATUS  VERSION  NAME` (site text
  escaped), then `✗ <site>: <code>: <message>` per failed site + `  diagnose:
  apvm site test <site>` (`ssh_*`, `sudo_*`, probe codes) or `  diagnose:
  see the run log <path>` (other codes, and the variant markers step's
  `probe_failed`), then `N of M sites listed; K
  failed. Log: <path>` (or `N sites listed. Log: …`). Site warnings (PHP
  notices around the list, unnamed plugins, both markers matching, `cannot
  read the variant markers of '<slug>' (exit N: …)`) are `warn <site>: …`
  lines on stderr.
- **Exit:** 0 when every site was listed; **1 when any site could not be
  listed** (the others are still shown), with `Error: site '<id>' could
  not be listed (<code>)` or `Error: N of M sites could not be listed`.
- **Status queries** (`status`, `is-*`): same read as `list`; `--project`
  shows the project's installed slugs per site (all of them `absent` when
  none is); `--all` every regular plugin (with an assertion, a plugin it
  cannot select — unknown status, unnameable, non-UTF-8 file — is an
  undetermined row, PLUGIN `—`, unless `--exclude`d; `--exclude` needs
  `--all`). `--expect active` = `active` or `active-network`; `installed`
  = anything but absent; `--version` is an exact string; `--variant` must
  be a known variant (`free`, `pro-de`, `pro-en`), and `pro-?` cannot be
  checked. `--ownership` checks each installed regular plugin's files
  (report only, never repaired): a mismatch is not met (`✗ ownership: 2
  entries not owned by uid 33: …`), a check that cannot tell (policy
  `off`, busybox `find`, an unreadable check, a must-use plugin) is
  undetermined; an absent plugin is not met (`not installed`). After the
  table: `<site> <plugin>: warn: N entries are writable by others (o+w):
  …` (never a mismatch) and `<site> <plugin>: run as root: <command>` per
  administrator command, then one `precaution:` line. `--expect absent` with
  `--version`/`--variant`/`--ownership` is refused.
- **Status exit:** **0** every row met · **1** only when a row is
  definitively not met (`Error: N of M checks not met`) · **2** refused
  before connecting (bad arguments, unknown site/group/server, project or
  variant, refused slug, unreadable inventory) · **3** nothing not met but
  some row or site could not be checked (unreachable, probe failed,
  `pro-?`; `Error: N of M checks could not be made`). An unreachable site
  is never "not installed". Without expectations: 0, or 3 if anything
  could not be read.
  `--quiet` (`is-*`) prints nothing at all, update notice included (`apvm
  wp is-active -s shop backwpup-pro --quiet && …`); refused input still
  prints its error.
- **Status output:** `SITE  PLUGIN  STATE  VERSION  VARIANT  CHECK`
  (`CHECK`: `✓`, `✗ expected active, found 'inactive'`, `? <why>`, `?
  <code>` for a failed site; omitted for a plain query unless a row cannot
  be told; `STATE` `absent`, `?` when unknown), failed-site lines with
  `diagnose:` as `list`, then `N met, N not met, N undetermined.` (plain:
  `N sites read.`) and the log (`<time>-status|is-installed|is-active.log`).

- **Activate / deactivate** (plan → confirm → apply → verify → report;
  each site under its site lock, `--lock-wait` seconds, default 60, then
  `site_locked`): not installed → `activate` `blocked` (`not_installed`),
  `deactivate` `skipped`; already in the state → `no-op`. Activations
  follow `Requires Plugins` order. **Boot check:** after each activation
  `wp option get siteurl` with plugins loaded; failing → `failed`
  `health_check_failed`, the plugin stays active and the result prints
  `recover: apvm wp deactivate <slug> -s <site> --no-load` (`--no-load`
  skips loading it: its deactivation hook does not run).
  **Siblings** (`backwpup` / `backwpup-pro`): activating one while the
  other is active **switches it off first** (asks for confirmation;
  without a terminal `-y` is required, `confirmation_required`; not turned
  back on if the activation fails); `--keep-siblings` keeps both active
  (the plan notes which one runs) and is required to activate both
  (`variant_conflict`). **Multisite:** a network-only plugin
  (`Network: true`) is network-activated without `--network`; `--network`
  over a site activation widens it (already network-active: no-op);
  `--network` on a single site is `invalid_input`. A switch beyond this
  site asks `network_switch` (`switches a sibling off beyond this site …`):
  a network-active sibling goes off network-wide (sites that activated it
  on their own keep it; the note names them), and a network activation
  also switches the sibling off on each other site that activated it on
  its own (`switch off backwpup on site N (<url>)`, siblings read again
  first: active since → `state_drifted`; `--keep-siblings` keeps them,
  the note naming the sites).
- **Uninstall / reset / delete** (same flow; always ask): two phases —
  active targets deactivated first (verified), then `wp plugin uninstall`
  / `uninstall --skip-delete` / `delete` in a process that did not load
  the plugin, so its uninstall routine runs (never WP-CLI's
  `--deactivate`). `uninstall`/`delete` check the folder's owner and
  group: a foreign owner blocks the item at plan time, before anything
  runs (`ownership_unfixable`; apvm never chowns; the message has the
  administrator's gated command); a wrong group is repaired without root. Not installed → `skipped` (`reset`:
  `blocked` `not_installed`). `reset` also deletes the plugin's
  translations. `DISALLOW_FILE_MODS` blocks all three
  (`file_mods_disallowed`) unless `--allow-file-mods`. **Siblings** are
  removed independently; the plan notes whether shared data is kept (the
  other edition active) or removed (inactive); removing both runs both
  cleanups. `reset --activate` restores an active plugin; an inactive one
  switches an active sibling off unless `--keep-siblings` (needed too to
  reset both with `--activate`, else `variant_conflict`). On a multisite,
  pass 1 also deactivates the plugin on each other site that activated it
  on its own (`deactivate on site N (<url>)`, `--url`, verified); a
  reinstall or `reset --activate` does not activate it there again
  (note). Right before each removal the network is read again: a site
  that activated the plugin since the plan stops the item
  (`state_drifted`, nothing removed).
- **Install --zip:** each zip is inspected first (one top-level folder =
  the slug, a `Plugin Name` header; a refused zip is `package_invalid`,
  exit 1, nothing reached) and listed under `Packages` (`PLUGIN VARIANT
  VERSION FILE`, `warn:` lines). Per site, under its lock, every package
  is uploaded to a private staging dir and checked (SHA-256, or size with
  a `no_checksum_tool` warning) before the first step, then `wp plugin
  install` (verified: main file + version), ownership, `--activate` in
  `Requires Plugins` order + boot check; staging removed. Installed
  already: `--if-installed fail` (default, `blocked` `already_installed`),
  `skip`, `replace`/`--force` (files; data and active state kept; asks),
  `reinstall` (data + files, re-activated if it was active; asks);
  `--activate --network` widens a site activation under both. A
  `Requires PHP`/`Requires at least` the site does not meet is `blocked`
  `requirements_unmet`; `DISALLOW_FILE_MODS` blocks unless
  `--allow-file-mods`; a same-version replace is `done` with a
  `replace_unconfirmed` warning. A fresh install asks nothing. The plan
  reads an installed plugin's variant (marker) and notes `replaces pro-de
  5.7.6 → pro-en 5.7.7`; actions/results name versions (`install 1.2.0`,
  `replaced 1.0 → 2.0 · active`). An upload is hashed as it streams: a
  zip changed since its inspection is `package_invalid`.
- **Install a build** (`<PLUGIN> <GIT_REF>`, as `apvm build`; with or
  without zips): `--variants` required for a plugin with several
  (`invalid_input` otherwise; `pro-de,pro-en` → `variant_conflict`),
  checked before any site, as is whether this platform can build it (Imagify on
  Windows without `--container`: `build_failed`); a `--zip` of a slug the build installs too is
  `variant_conflict` before any site; a `<PLUGIN>` ending in `.zip` hints
  `--zip`. Shown as `Source   backwpup pro-en · PR #123 (built after
  confirmation; …)`; built (cache-aware, `apvm build`'s summary, stderr
  with `--json`) only after the confirmation and only if a site runs a
  step — never with `--dry-run`; only then are the config, token and
  cache touched. Failed build: `build_failed` (`build_timed_out` at a time
  limit: `--build-step-timeout <SECS>` per step, default 1800, and
  `--build-timeout <SECS>` in all, default 3600; both need `<PLUGIN>` and
  limit the build only, not the sites; an `advice:` line names the one to
  raise; the run log's `build:` line has one that is not the default, e.g.
  ` build-step-timeout 90 min`), nothing changed (missing
  branch/tag/commit, unknown release, unreadable config, which is warned
  about before the plan: `invalid_input`). An untrusted fork PR asks `[y/N]` when the build
  starts (stdin and stderr terminals; stderr with `--json`), before any
  site is locked; `--trust-fork` builds it unasked; `-y` never approves
  it; declined / no terminal / moved since the yes: `not_approved`,
  nothing changed; a yes logs `build approved: commit <sha7>`. The system's PHP is
  warned of as in `apvm build` and logged (`advice: …`).
  `--repo <DIR> [--uncommitted]` (needs `<PLUGIN>`) builds from a local
  clone as `apvm build --repo` does: opened first (relative to the CWD,
  its root used), so a path that is no repository is `invalid_input`
  before any site (`--dry-run` included; it builds nothing), and one not
  opened within those limits `build_timed_out` (`advice:` lines: check its
  disk or mount, then the option to raise); shown as
  `Source   wp-rocket · HEAD (local: /src/wp-rocket[, + uncommitted
  changes]; built after confirmation; not cached)`; never cached
  (`--no-cache` accepted, redundant); an untrusted clone asks as a fork PR
  does (or `--trust-fork`); `--uncommitted` on a ref that is not `HEAD` is
  `invalid_input`; the run log's `build:` line has ` local '<root>'[
  +uncommitted]`. `--from-repo <OWNER/REPO>` (needs `<PLUGIN>`; conflicts
  with `--repo`) builds from another GitHub repository as `apvm build
  --from-repo` does: a `release:` ref is `invalid_input` before any site;
  shown as `Source   wp-rocket · PR #3 (repo: <o/r>; built after
  confirmation; not cached)`; another owner's repository asks as a fork
  PR does (or `--trust-fork`); not found: `invalid_input`; the run log's
  `build:` line has ` repo '<o/r>'`. `--license <NAME>` (needs `<PLUGIN>`,
  only `wp-rocket`) puts a [stored license](#wp-rocket-with-its-license---license)
  into the zip installed: looked up before any site (`--dry-run` included), with
  the same refusals (site, group and server ids and `--zip` paths are searched for
  a key too), all `invalid_input`; the `Source` line ends `; license <name>)`, the
  run log's `build:` line has ` license '<name>'`. A default license is never used:
  `warn  the default license is not used for installs: …` (`--json`: `warnings`, kind
  `default_license_not_used`), silenced by `--no-license`. A `--ver` the
  build would refuse (other than letters, digits, `.`, `_`, `+`, `-`;
  max 64; or with `+apvm-` in it, which is reserved) is `invalid_input` before any site. A bare `N`/`#N` shows as `PR #N or branch N`. Ctrl-C
  ends apvm at once; a temp dir it leaves (`apvm-deploy-*`, only yours to
  read, with the key for `--license`) is swept by a later build after
  a day; on Windows delete it yourself. Ctrl-C during an upload or install can
  leave the zip, key included, on the server too (`<remote_tmp_dir>/apvm.*`,
  private to the plugin files' owner; swept by an install there after a day),
  and the site's lock: how to go on is in
  [sites.md](references/sites.md#after-ctrl-c).
  Binding that adds a reason asks again (`confirmation_required` without a terminal, unless `-y`). A run that
  fails before its report ends its log with `failed: <code>: <message>`
  and prints `Log: <path>` on stderr.
- **Output:** the plan (`SITE  PLUGIN  NOW  ACTIONS`, `note:`/`warn:`),
  then `Results` (`✓ shop  backwpup-pro  done  backwpup switched off ·
  activated · boots`; failures with `stopped at:` command, exit, stderr),
  then `N done, N failed. Log: <path>` (`<time>-<verb>.log`), then, after
  any file change (install, replace, uninstall, reset, delete),
  `Note: if PHP-FPM on these servers runs OPcache without timestamp checks
  (opcache.validate_timestamps=0), reload PHP-FPM to serve the new plugin
  code.` (a `hint` with `--json`; apvm never resets OPcache, WP-CLI cannot).
  `--dry-run` ends `Dry run: nothing changed (applying asks: …).`;
  declined: `Aborted. Nothing changed.` (exit 0). **Exit:** 0 every item
  done/no-op/skipped; 1 anything blocked/failed/unknown, a failed site,
  refused input; 2 clap errors.
- **Ownership** (`apvm wp ownership`, plan §6.8; each site under its
  lock; nothing asks): every entry must be the plugins directory's
  `U:G`, directories with its group bits (+ setgid), files with its group
  read/write bits. Without `--fix` (or policy `check`): report only;
  policy `off`: `skipped` (`not checked: …`, no lock, exit 0; gate on
  `wp status --ownership`, which exits 3). `-y` does nothing here.
  `--fix` (policy `mirror`): `chgrp` when only the group differs, `chmod
  g+…` for missing bits, each re-checked, as the identity. A **foreign
  owner** (or a root identity, `--allow-root`) is never repaired:
  `failed` `ownership_unfixable`, with lines under the row: `found:` (the
  first 20 entries per kind), `not repaired:` (check only), `run as
  root:` (one gated `l=$(find T ! -type d -links +1 -print) && test -z
  "$l" && chown -R -P -h -- +U:+G T`, else `chgrp`, then the `chmod`s)
  and `precaution:` (run them only while no process of another account
  can write there: stop PHP-FPM or the web server, cron/WP-Cron,
  FTP/SFTP sessions). `mirror-root` acts as `mirror` (`note:` says so).
  A clean check reads `ownership matches (uid 33, gid 33, directories
  g+rwxs, files g+rw)`; repairs show as `repaired: <command>`.

- **Run** (`apvm wp run`; [reference](references/sites.md#apvm-wp-run--any-wp-cli-command)):
  apvm's flags before `--`, WP-CLI's after (verbatim: no shell reads
  them). WP-CLI globals other than `--url`, `--skip-plugins`,
  `--skip-themes`, `--user`, `--format`, `--debug`, `--quiet` are refused
  (`--exec`, `--require`, `--path`, …), and `shell`, `db cli`, `server`,
  `package`, editors (`invalid_input`, before connecting). Read-only
  commands (`plugin list|get|is-active…`, `option get`, `core version`,
  `search-replace --dry-run`, …) run directly; anything else (`eval`
  included: `runs arbitrary PHP`) asks `Run `wp …` on N sites: <ids> (may
  write)? [y/N]`, `-y` without a terminal (`confirmation_required`).
  Arguments over 131071 bytes (1 MiB together) are refused.
  Runs as the site's identity and WordPress user (`--user=<ID>` unless
  given); `--timeout` 1–1500 s. **One site:** WP-CLI's raw stdout/stderr
  and **its exit status**; 255 = apvm could not run it (refused, SSH,
  probe, lock, no confirmation) or did not see it end (timeout, lost
  connection: it may have run in part, outcome unknown). **Several:** a block per site (`── shop ·
  exit 0`, `  | ` stdout, `  ! ` stderr, escaped), exit 0 only if every
  site exited 0, else 1.

```sh
apvm wp list -s shop                         # every plugin on one site
apvm wp list -g qa backwpup-pro              # one plugin on a group's sites
apvm wp list --all-sites --project backwpup --json
apvm wp list --server eu-1 --status active -j 8
apvm wp status -g qa backwpup-pro --expect active --variant pro-en --version 5.7.7
apvm wp status --all-sites --project backwpup --json
apvm wp is-active -s shop backwpup-pro --quiet && echo "pro is active"
apvm wp is-installed -g qa akismet hello      # 0 only if both are on every site
apvm wp is-active -s multi akismet --network   # network-active (multisite)
apvm wp activate -s shop akismet                # activate + boot check
apvm wp activate -g qa backwpup-pro -y          # switches backwpup off first
apvm wp activate -s shop backwpup backwpup-pro --keep-siblings
apvm wp deactivate -s shop broken-plugin --no-load   # recover a site it breaks
apvm wp deactivate --all-sites --project backwpup --dry-run --json
apvm wp uninstall -g qa backwpup-pro -y         # deactivate, then data + files
apvm wp reset -s shop backwpup --activate -y    # fresh data, active again
apvm wp delete -s shop --all --exclude akismet --dry-run
apvm wp install -g qa backwpup 123 --variants pro-en --activate   # build, then install
apvm wp install -g qa backwpup 123 --variants pro-en --build-step-timeout 7200 --build-timeout 10800   # a slow build: 2 h for a step, 3 h in all
apvm wp install -s shop wp-rocket HEAD --repo ~/src/wp-rocket --uncommitted   # local clone
apvm wp install -s shop wp-rocket pr:3 --from-repo <owner>/<repo>   # another GitHub repo
apvm wp install -s shop wp-rocket pr:12 --license reseller --activate   # with a stored license
apvm wp install -s shop wp-rocket pr:12 --container                 # built in a container, then installed
apvm wp install -g qa --zip child.zip --zip parent.zip --activate   # parent first
apvm wp install -s shop --zip backwpup-pro.zip --force -y           # replace files
apvm wp ownership -g qa --project backwpup      # report only
apvm wp ownership -s ftpsite backwpup-pro --fix # repair as the site's identity
apvm wp status -g qa backwpup-pro --ownership   # assert ownership (exit 1 if not)
apvm wp run -s shop -- option get siteurl       # raw output, WP-CLI's exit code
apvm wp run -g qa -y -- cache flush             # may write: -y without a terminal
```

---

### `apvm skill <SUBCMD> [-g|--global] [--target all|claude|agents]`

Installs or removes **this very skill** (`apvm-cli`) as an
[agent skill](https://agentskills.io/specification), for Claude Code and
other agents. Mostly for humans setting up a machine or project — but run it
if the user asks.

| `--target` (default `all`) | Project (default)           | Global (`-g`/`--global`)    | Read by |
|----------------------------|-----------------------------|-----------------------------|---------|
| `claude`                   | `./.claude/skills/apvm-cli/` | `~/.claude/skills/apvm-cli/` | Claude Code |
| `agents`                   | `./.agents/skills/apvm-cli/` | `~/.agents/skills/apvm-cli/` | Codex, OpenCode, Gemini CLI, GitHub Copilot |
| `all`                      | both of the above           | both of the above           | all of them |

| Subcommand  | Effect on each selected target directory |
|-------------|------------------------------------------|
| `install`   | Write the skill there (directories created, existing install or symlink replaced; a directory without `SKILL.md` is refused) |
| `uninstall` | Remove exactly that directory — parents and other skills are never touched |

Behavior notes:

- The skill files are **embedded in the binary at compile time** — the
  command is fully self-contained (no network, works offline) and the
  installed skill always matches the binary version exactly. Every target
  gets the same bytes.
- Each target is reported on its own line (`Claude Code: …`,
  `other agents (.agents): …`). **Every** selected target is tried, even after
  one fails; the command then exits 1 with
  `Could not install|remove the skill for N of M target(s): <labels>`.
- A project `install` outside a git repository prints one **warning** but
  still installs (informational only).
- `install` **refuses** (that target fails, nothing written there) to replace
  a directory without a `SKILL.md` — move or delete it manually. A symlink
  there (even dangling) is replaced by a real copy; its target is never
  touched.
- `uninstall` succeeds (exit 0) for a target where the skill is not
  installed (`nothing to do`) — idempotent. It **refuses** (that target fails)
  to remove a path that is a symlink, a file, or a directory without a
  `SKILL.md`, telling you to delete it manually.
- **Duplicates** (identical content): GitHub Copilot reads both
  `.claude/skills` and `.agents/skills` in a project, so it may list
  `apvm-cli` twice — to keep one copy, install with `--target claude` or
  `--target agents`, or `apvm skill uninstall --target <the other>`. Codex
  lists it twice when it is installed both globally and in the project
  (`.agents`): uninstall one scope. OpenCode reads `~/.claude/skills` too but
  shows one entry.
- If `~/.agents/skills` (the **parent**) is a symlink to `~/.claude/skills`,
  both targets are the same directory: `--target agents` then also changes the
  Claude Code copy (and vice versa).

```sh
apvm skill install                      # this project, both targets
apvm skill install -g                   # all projects (~/.claude and ~/.agents)
apvm skill install --target claude      # this project, Claude Code only
apvm skill install -g --target agents   # all projects, other agents only
apvm skill uninstall                    # remove both from this project
apvm skill uninstall --global           # remove both all-projects copies
apvm skill uninstall --target agents    # remove only ./.agents/skills/apvm-cli
apvm --verbose skill install            # also list the embedded files
```

---

### `apvm update`

Self-update. Fetches the **latest GitHub Release** from
`wp-media/automation-plugin-version-manager`, compares versions with semver,
downloads the platform-appropriate binary, verifies its **SHA-256** against
`checksums.txt`, and atomically replaces the running binary via
`self-replace` (`rename(2)` on Unix, helper process on Windows).

Supported artifact names:

| OS      | Arch  | Artifact                          |
|---------|-------|-----------------------------------|
| macOS   | arm64 | `apvm-darwin-arm64`               |
| macOS   | x64   | `apvm-darwin-x64`                 |
| Linux   | x64   | `apvm-linux-x64-gnu`              |
| Linux   | arm64 | `apvm-linux-arm64-gnu`            |
| Windows | x64   | `apvm-win32-x64-msvc.exe`         |

For an unsupported `(os, arch)` pair, the command tells you to install from
source: `cargo install --path crates/cli`.

A successful update also refreshes **exactly the installed global** skill
targets (`~/.claude/skills/apvm-cli/`, `~/.agents/skills/apvm-cli/`) via the
new binary's `skill install --global --target <all|claude|agents>`, printing
`<label>: refreshed <path>` per target (labels `Claude Code`, `other agents
(.agents)`). It never creates a missing target, and only a real directory
holding `SKILL.md` counts as installed. Anything else at a target's path (a
symlink, even dangling — e.g. a dotfiles link; a directory without `SKILL.md`;
a file) is never written and is reported with a dim line: `<label>: <path> is
not an apvm-installed skill (symlink|no SKILL.md|not a directory|cannot be
inspected) — not refreshed` (refresh it yourself, or replace it with `apvm skill install -g
--target <claude|agents>`). With nothing at either path, nothing is printed.
When exactly one is installed (and nothing occupies the other's path), a dim
hint follows on every update: `Other agents can use it too: apvm skill install
-g --target <missing>`. Non-fatal: a failure only
warns `Could not refresh the installed agent skill: …` and suggests the same
command to run manually. Project-local copies are not touched: re-run
`apvm skill install` inside each project.

A successful run also records the checked version and timestamp in
`~/.apvm/update-check.json`, keeping the background update notice (see
[Global conventions](#global-conventions)) in sync so it does not immediately
re-report. Every **other** command performs that same version check
automatically in the background (throttled to once per hour) and only reports —
it never self-updates.

---

### `apvm uninstall [-y|--yes]`

Removes the `apvm` binary and its containing `bin/` directory
(`~/.apvm/bin/`), plus each **global** skill copy installed
(`~/.claude/skills/apvm-cli/`, `~/.agents/skills/apvm-cli/`). The plan lists
one `Skill  :` row per copy found (`(global agent skill for Claude Code)`,
`(… for other agents (.agents))`); each removal prints
`Removed the global agent skill for <label>: <path>`. Skill removal is
non-fatal: a refusal (symlink, stray file, no `SKILL.md`) prints
`warn  Could not remove the global agent skill for <label>: …`, the other
copy and the binary are still removed, exit 0. If `~/.agents/skills` is a
symlink to `~/.claude/skills`, both rows name one directory (the second marked
`same directory as above`), removed once. Does **not** remove
`config.json`, `licenses.json` and its `.default`, the cache, or **project-local** skills
(`./.claude/skills/apvm-cli`, `./.agents/skills/apvm-cli` in individual repos) — remove those per project
with `apvm skill uninstall` (both targets by default) *before* uninstalling
the binary. If apvm has images in Docker or Podman (asked for 5 s at most), the plan ends with
`Build images stay in docker: remove them before with 'apvm container clean', or afterwards with
'docker image rm <each image>'` (`--json`: a `hint`). That command removes nothing else.

- **Unix:** `unlink(2)` — kernel keeps the inode alive until the process exits.
- **Windows:** renames the `.exe` aside and spawns a helper with
  `FILE_FLAG_DELETE_ON_CLOSE`.

```sh
apvm uninstall          # prompts for confirmation
apvm uninstall -y       # skip confirmation (same as --yes)
```

---

## GitHub token resolution order

Resolved in order on every build (cached after first hit):

1. `apvm config set token <PAT>`
2. `GITHUB_TOKEN` env var
3. `GH_TOKEN` env var
4. `gh auth token` (requires `gh` CLI ≥ 2.17.0)
5. `~/.config/gh/hosts.yml`

Required for private repos only (a public repo's PRs build without one;
`--repo` builds never use one; `--from-repo` sends it to git only for a
repository GitHub says is private). Recommended for public repos (5,000 vs 60
req/hr). Git operations use it for private plugins only (passed through
git's environment, never a URL or file; needs git ≥ 2.31), so a stale
token never breaks a public build's clone.

---

## Plugin-specific quick reference

| Plugin     | `--ver`        | Variants             | Default variants | WordPress slug(s) | Notes                                                   |
|------------|---------------|----------------------|------------------|-------------------|---------------------------------------------------------|
| `backwpup` | Required, defaults to `9.99.99` | `free`, `pro-de`, `pro-en` | `free, pro-en`   | `free` → `backwpup`; `pro-de`, `pro-en` → `backwpup-pro` (marker: `inc/Pro/License/License.php`) | Private. Supports GitHub Release downloads (`release:`). Free and pro form a family (conflict when both active, shared data). |
| `wp-rocket`| Optional      | _(none)_             | _(all)_          | `wp-rocket`       | Public. `--ver` rewrites source version into the artifact. The only one that takes `--license <NAME>`. |
| `imagify`  | Optional      | _(none)_             | _(all)_          | `imagify`         | Public. apvm downloads none of its releases (few have a zip) — build from the tag instead of `release:`. On Windows only with `--container` (or in WSL). |

---

## Common error patterns

| Symptom                                                          | Likely cause / fix                                                                |
|------------------------------------------------------------------|-----------------------------------------------------------------------------------|
| ``The cache database is corrupt — run `apvm cache repair` to recover it.`` | Follow the hint: `apvm cache repair` keeps a copy of the DB, resets it in place (unreadable rows, `corrupt stored metadata`: clears them) and rebuilds the index. |
| `… the store database at <path> is in use by another process or store handle; close them and try again` (from `repair`) | Another apvm process (a running build, a Node service) holds the corrupt DB open, and SQLite can only reset a file it can no longer read once nobody has it open. Nothing was changed. Stop them, then run `apvm cache repair` again. |
| `… is an SQLite database that apvm did not create; refusing to use it` / `… is a symbolic link; refusing to follow it` | The cache dir's `apvm.db` is someone else's database, or a symlink. apvm never writes to either. Re-point the cache dir. |
| `- [<project>] <file>: invalid record: …` (from `verify`) | The DB row for that file is inconsistent (tampering). `apvm cache gc` removes it; the next build caches the file again. |
| `… the store database in <dir> is missing, empty or half-repaired (N re-indexable build(s) on disk)` | The DB was deleted or truncated while cached files remain, or a repair was interrupted. `apvm cache repair` rebuilds it from the builds on disk; `gc`, `clean` and builds refuse to write until then. |
| `⚠ the artifact cache at <dir> needs repair: … This run neither reads nor writes the cache …` (during `build`) | The cache DB is corrupt (or lost while builds remain); the build still succeeds, uncached. Run `apvm cache repair` (the warning also names the Node equivalent, `apvm.cache().repair()`); builds cache again from then on. |
| `⚠ this build could not be stored in the artifact cache (…); it is not cached` (also `this release download …`) | Writing to the cache failed (disk full, permissions, a replaced database). The output is still delivered; only caching was skipped. Check the reason, then `apvm cache verify` / `apvm cache gc` — or `apvm cache repair` when the reason says the database is corrupt or malformed. |
| `⚠ this build is only partly in the artifact cache; removed from it meanwhile: …` (also `this release download …`) | The named files left the cache, or were changed there, during the run (e.g. a cache clean in another process). The output is complete; the next build that needs them makes them again. If builds of a single variant keep rebuilding, run `apvm cache gc`. |
| `⚠ this build was not written to the artifact cache within 60s; it may not be cached` (also `this release download …`) | Another apvm process holds the cache's lock, or the disk is very slow. The output is complete; only caching was given up. The next build of the same reference caches it. |
| `⚠ the artifact cache at <dir> is unavailable: …` (during `build`) | The cache dir cannot be used (permissions, a file in the path, someone else's data, a newer apvm's DB). The build still succeeds, uncached. Fix or re-point the cache dir (see the next rows). |
| `… refusing to use <dir> as an artifact store: it is not an apvm cache, yet already contains '<entry>' …` | The cache dir holds other data: anything at all when a cache would be created there, or store-shaped dirs without apvm's `.apvm.lock` file (whatever `apvm.db` holds). Nothing was changed. Point the cache at a new or empty directory (source: `APVM_CACHE_DIR` if set, else config `cache-dir`, else `~/.apvm/cache`). |
| `Error: IO error: cannot access cache directory '<path>': …` / `… is a symbolic link to a missing target` | `<path>` is the effective cache dir (as above). One of its components is a regular file, a parent can't be traversed, or the dir is a dangling symlink. Fix or re-point it — note `apvm config get cache-dir` shows the config/default only, not `APVM_CACHE_DIR`. On Windows such a path may just print "Cache is empty". |
| `Error: The build was stopped: step '…' did not finish within 30 min (raise it with --step-timeout <SECS>)` / `… it did not finish within 1 h (raise it with --timeout <SECS>)` (`wp install`: `build_timed_out`, without the option; an `advice:` line names it: `--build-step-timeout` or `--build-timeout`) | A step or the whole build reached its time limit; its processes were killed. See `--verbose` for what it hangs on (network, a tool waiting); if it is only slow, raise the limit. |
| `Error: IO error: Failed to create output directory '<dir>': …` / `… Failed to write artifact '<file>': …` (a release download: `Build error: …`, `Failed to write asset`) | `[OUTPUT]` cannot be used: no permission, a file in its place (or a directory in the zip's), a full disk. Nothing is wrong with the build. Fix the path or pass another one. |
| `Error: a container build needs Docker or Podman, and neither is installed …` / `docker is installed but does not answer: …` / `your user may not use Docker …` (`container_unavailable`) | `--container` or config `container true` without a usable engine. Install or start one, as the message says; trusted code can use `--no-container`. |
| `Error: the build image could not be made (docker, PHP 7.4): …` / `the engine's disk has … free …` (`container_failed`) | The first container build downloads from Docker Hub, `dl-cdn.alpinelinux.org` and `getcomposer.org`; the line after the reason says what helps (try later, log in, free space). |
| `… the connection to the engine ended before the command did …` (`container_failed`) | A relay or proxy between apvm and Docker ended the connection while a command still ran: socat, one with an idle timeout, most likely Windows' own from `127.0.0.1` to a Docker in WSL 2 (`DOCKER_HOST=tcp://127.0.0.1:…`). The container's own connection may go first: `the container ended during '…'`. Nothing was delivered or cached. Use an `ssh://` address, or run apvm where the engine runs. |
| `Error: the container could not be started: … duplicate mount destination` (`container_failed`) | A line of `mounts` in Podman's `containers.conf` (on macOS and Windows also the one in the Podman machine) puts something in a place where apvm has a folder of the container's own: `/dev/shm`, `/dev/mqueue`, `/run`, `/run/secrets`, `/tmp`, `/var/tmp`. Take that line out; `volumes` in these places are ignored. |
| `Error: podman gives every container something of this machine: … A build of code of others does not start with that: …` (`container_failed`) | Podman's own settings (`volumes`, `mounts` or `devices` in `containers.conf`, or `mounts.conf`) put files of this machine, or of the Podman machine, into every container, and the code is untrusted: refused even when approved. Take the lines out. Never build such code with `--no-container` instead. |
| `Error: PR #N is from a fork; re-run with --trust-fork to build it` (`build`, `wp install`: `not_approved`) | The PR's code lives in another owner's repository and stdin or stderr is not a terminal, so nobody could approve it (`-y` never does). Nothing was served, cloned or run. Pass `--trust-fork` only if you trust that code (it runs its npm/composer scripts as you). |
| `Error: Local repository '<root>' <reason>; re-run with --trust-fork to build it` (`build --repo`, `wp install --repo`: `not_approved`) | The clone may not hold the registry repository's code (no `origin`, a foreign `origin`, a branch tracking a PR ref or a foreign remote) and nobody could approve it (no terminal). Nothing was cloned or run. Pass `--trust-fork` only if you trust that code. |
| `Error: Local repository '<root>' was not approved; nothing was built` / `… changed since you approved it (abc1234 → def5678); run the command again` | You answered anything but `y`/`yes`; or the ref (e.g. `HEAD`) moved between the question and the build: the approved commit only is ever built, even if the new one would be trusted. Nothing was cloned or run; run the command again. |
| `Error: Local repository '<path>' is not in a git repository` / `does not exist` / `is a bare repository (no work tree)` / `is outside the repository's work tree (e.g. inside .git)` | `--repo` must name a directory inside a clone's work tree (`wp install`: `invalid_input`, before any site). |
| `Error: Local repository '<root>' is not a <plugin> repository: <file> missing at the built commit (is it the right directory?)` | The clone (or the parent repository `--repo` resolved to: check the `(local: …)` root) is not that plugin. |
| `Error: Local repository '<root>' can build uncommitted changes only on top of HEAD's commit (…), but the ref to build is commit …` | `--uncommitted` builds on top of `HEAD` only (checked before any trust question): build `HEAD`, or drop `--uncommitted`. |
| `Error: Local repository '<root>' has symlinks that resolve outside it, into .git, at their own directory or nowhere: …` | `--uncommitted` refuses such links, committed ones included. Remove or replace them, or build without `--uncommitted`. |
| ``Error: Git error: … a local repository build takes a local ref; for a PR, build `pr:N` from the registry repository …`` | `pr:`/`release:`/keyword refs don't apply to `--repo`. Use `pr:N` without `--repo` (forks work), or `gh pr checkout N` then `--repo`. |
| ``… it is probably a partial clone; run `git fetch --refetch` or use a full clone`` / `… the repository is shallow …` | The clone lacks the commit's objects. Follow the hint. |
| `Error: PR #N is from a fork and was not approved; nothing was built` | You answered anything but `y`/`yes` to `Build it? [y/N]`. |
| `Error: Repository <o/r> is not <registry>'s own code; re-run with --trust-fork to build it` / `Code from <o/r> was not approved; nothing was built (…)` (`build --from-repo`, `wp install --from-repo`: `not_approved`) | Another owner's repository and nobody could approve it (no terminal; `-y` never does), or you answered anything but `y`/`yes`. Nothing was cloned or run. Pass `--trust-fork` only if you trust that code. |
| `Error: Repository <o/r> changed since you approved it (abc1234 → def5678); run the command again` (`not_approved`) | The ref got a new push between your yes and the build; nothing unapproved was built. Re-run and review the new commit. |
| `Error: Repository '<o/r>' was not found on GitHub: check the name; a private repository needs a GitHub token with access to it` (`--from-repo`; `wp install`: `invalid_input`) | Typo, or a private repository (e.g. an advisory fork) your token can't read, or a published advisory's deleted fork. Check the name and the token (`apvm config get token`, `gh auth status`). |
| `Error: '<ref>' is a release: a build from another repository (<o/r>) can't download prebuilt release assets; …` / `Repository '<o/r>' is the <plugin> project's own repository: drop --from-repo to build from it` (`wp install`: `invalid_input`) | `--from-repo` builds source only; and the registry repository is built without it. |
| `Error: Git error: PR #N comes from a fork and its head commit is unknown; a fork PR builds only the commit it was resolved at, so it is not built` / `Git error: <ref> of <o/r> resolved to no full commit SHA; …` (`--from-repo`) | GitHub gave no full commit for the fork PR (or the other repository's ref), so it can't be pinned (nor approved for one commit); refused before anything is asked, cloned or run, `--trust-fork` included. Retry later; if it persists, check the PR on GitHub. |
| `Error: PR #N changed since you approved it (abc1234 → def5678); run the command again` | The PR got a new push between your yes and the build; nothing unapproved was built. Re-run and review the new commit. |
| `Error: Git error: PR #N: the fetched refs/pull/N/head doesn't contain resolved commit <sha> (the PR was pushed to, or GitHub hasn't updated the ref yet); …` | The fork PR got a new push between resolving (and approving) and fetching, or GitHub's ref still lags behind its API; nothing was built. Re-run to resolve it again (and review a new head). (A same-repo PR builds the fetched head with a `⚠ PR #N moved …` warning instead.) |
| `Error: Cache error: PR #N comes from a fork (owner:branch) not owned by the registry owner; such builds are never cached, so there is nothing to warm: build it instead` (`--warm-cache`) | Builds of forks the registry owner doesn't own are never stored (the cache holds no trust), so such a warm gains nothing (a fork of the owner warms normally); it is refused before any approval question, nothing was cloned or run. Build it without `--warm-cache` (a cached build of its commit is still served). |
| `Error: Git error: checked out <sha> but expected <sha>` (`build`, PR or commit ref) | After checkout HEAD was not the commit resolved (or approved), so nothing was built. Re-run; if it repeats, check the git setup (hooks, `core.hooksPath`). |
| `Error: Git error: Failed to fetch PR #N: …` / `… Failed to check commit '<ref>': …` (`build`, `wp install`, a bare reference) | GitHub failed without confirming the PR or commit is absent (network, token, rate limit, outage); a GitHub answer shows as `GitHub API error: <HTTP status>: <GitHub's message>` (e.g. `401 Unauthorized`, `403 Forbidden`); retry or fix the token. A confirmed miss reads `Could not resolve '<ref>' …` (`invalid_input` in `wp install`). |
| `… terminal prompts disabled` followed by `hint: the GitHub token was rejected (invalid or expired)` (`build` of a private plugin) | GitHub refused the token. Fix or refresh it (`apvm config set token …`, `GITHUB_TOKEN`, `gh auth login`). |
| `Error: Configuration error: the GitHub token (source: <source>) cannot be used: …` (`list`, `info`, `build`, `update`, `wp install` of a build; `invalid_input`) | It is blank or holds a line break (e.g. a `.env` file with Windows line endings), another control or a non-ASCII character. Fix it at that source; no other source is tried. |
| `Error: Git error: Private repositories need git >= 2.31: …` | The system git is too old to receive the token. Upgrade git. |
| `Error: Cache error: cannot list store directory <dir>: …`      | The cache dir exists but can't be read (permissions). apvm refuses rather than mistake it for an empty cache. Fix its permissions. |
| `✗ ssh_host_key_unknown: the server's host key is not known: …` (`server test`/`site test`/`add`) | ssh does not know the server's host key. Check its fingerprint with the server's administrator, then rerun with `--trust-new-host-key`. A ProxyCommand's own ssh is not reached by that flag. |
| `✗ ssh_host_key_changed: …` | The server's key differs from the known one (or is revoked): possibly an attack. Once the new key is confirmed, run the printed `ssh-keygen -R '<name>'` and rerun with `--trust-new-host-key`; never remove a revoked key. |
| `✗ sudo_password_required` / `sudo_not_allowed` / `sudo_requiretty` | The login user cannot run WP-CLI as the site's identity without a password; the message names the fix: the rule to add (`deploy ALL=(www-data : www-data) NOPASSWD: ALL`) or, for requiretty, `Defaults:deploy !requiretty` ([recipes](references/sites.md#sudoers-recipes)). |
| `Error: <kind> '<id>' was not added: its test failed (<code>)…` | `server add`/`site add` tested the record, the test failed, and it was not saved (answered no, or stdin, or with `--json` stderr, is not a terminal). Fix the problem, or pass `--no-test`. |
| `Error: N of M sites failed the test` / `site '<id>' failed its test (<code>)` | `site test` (or `server test`) printed every result; at least one failed. Exit 1. With `--json` the report has `"ok": false`. |
| `Error: N of M sites could not be listed` / `site '<id>' could not be listed (<code>)` | `apvm wp list` showed every site it could list and a `✗ <site>: <code>: …` line for each one it could not, with its `diagnose:` line (`apvm site test <site>` for SSH, sudo and probe codes, which prints remedies; otherwise the run log). Exit 1. |
| `Error: N of M items not done` (`apvm wp install`/`activate`/`deactivate`/`uninstall`/`reset`/`delete`/`ownership`) | The `Results` table says why per item (`<code>: …`, `stopped at:`). `already_installed`: pick `--if-installed skip\|replace\|reinstall`. `requirements_unmet`: the zip needs a newer PHP/WordPress than the site's. `upload_corrupted`/`insufficient_space`/`staging_failed`: the upload to the server's temp dir failed (rerun; free space; `site test`). `ownership_unfixable`: for `wp ownership`, try `--fix`; a foreign owner needs an administrator to run the printed `run as root:` command under its `precaution:`. `file_mods_disallowed`: the site sets `DISALLOW_FILE_MODS`; add `--allow-file-mods` if changing files there is intended. `health_check_failed`: the plugin broke WordPress and is still active; run the printed `recover:` command (`apvm wp deactivate <slug> -s <site> --no-load`). `site_locked`: another run holds the site; wait, raise `--lock-wait`, or, only if that run was interrupted (check first what the printed `unlock:` line names), `apvm site unlock <site>`. `variant_conflict`: siblings activated together need `--keep-siblings`; two zips (or variants) of one slug cannot both install: pass one. |
| `Error: invalid plugin package '<file>': …` (`apvm wp install --zip`) | The zip breaks an inspection rule (not a zip, several top-level folders, no `Plugin Name` header, too large, unsafe paths…). Nothing was sent. Fix or rebuild the zip. |
| `the lock of site '<id>' changed since it was shown …` / `… is not the site identity's lock (…); nothing removed` | `apvm site unlock`: another run took the site while you were confirming (rerun to see the new holder), or the entry at the lock's name belongs to another account or is no lock directory (its owner or an administrator must remove it). Exit 1, nothing removed. |
| `` `wp …` needs a confirmation (may write), but stdin is not a terminal: pass -y to run it `` (`apvm wp run`) | The command is not read-only (`eval`: `runs arbitrary PHP …`). Nothing ran; with one site the exit is 255. Rerun with `-y` if it is meant to write. |
| `Error: <site>: <code>: …` exit 255 / `Error: N of M sites exited non-zero` (`apvm wp run`) | One site: apvm could not run the command (its `diagnose:` line says where to look), or with `timeout` / `ssh_connection_lost` did not see it end (it may have run in part: check the site before rerunning a write); any other exit is WP-CLI's own. Several: the blocks show each site's output; `not run` blocks give the code. |
| `<WP-CLI ARGS>[<i>]: …` (`apvm wp run`) | That argument is refused (a WP-CLI global such as `--exec`/`--require`/`--path`, an interactive or long-running command). Remove it; `--url`, `--user`, `--skip-plugins`, `--skip-themes`, `--format`, `--debug`, `--quiet` are allowed. |
| `this run needs a confirmation (…), but stdin is not a terminal: pass -y …` | A switch of BackWPup free/pro, an install with `replace`/`reinstall`, an uninstall, reset or delete asks first; stdin is not a terminal. Review the printed plan, then rerun with `-y` (or `--dry-run`). |
| `Error: N of M checks not met` / `… could not be made` (exit 1 / 3) | `apvm wp status`/`is-*`: the table's `✗` rows were definitively not met (exit 1), or only `?` rows remain (unreachable site, probe failed, `pro-?`: exit 3; rerun, or `apvm site test <site>`). With `--quiet` nothing is printed: read the exit code. |
| `Error: invalid server '<id>':` + one `--flag: …` line per problem | The listed flag values break a rule (see [references/sites.md](references/sites.md)); nothing was written. |
| `Error: <path>: invalid inventory:` + `servers[N].…` lines | The inventory file was edited by hand into an invalid state. apvm never rewrites it: fix the listed fields (or point `APVM_INVENTORY` elsewhere). |
| `license file '<path>' can be read by other users (mode …)` / `belongs to another user` / `cannot be created: the folder … belongs to another user` / `cannot be made private on this file system` | apvm refuses a license file that is not private to its user. `chmod 600` it, run apvm as its owner (not with `sudo`), or point `APVM_LICENSES` at a file elsewhere (containers, WSL's `/mnt/c`). |
| `license file '<path>' is a symbolic link …` / `is not valid (…)` | Not followed, not repaired. Point `APVM_LICENSES` at the real file; fix the place named, or delete the file and add the licenses again. |
| `a license named '<name>' exists already` / `no license has that name (…)` | Pass `--replace`, or choose another name; `apvm license list` shows the names. From `--license`: `<NAME>` is the license's name, not its key; `apvm license add` stores one. |
| `license '<name>' changed while you were confirming; nothing was removed` | Another process replaced or removed the license during the `license remove` prompt. Run the command again. |
| `license '<name>' changed meanwhile; nothing was changed: run the command again` | The same during `license edit`. |
| `a license named '<name>' exists already: choose another name, or remove that one first` | `license edit --name` with another license's name. There is no `--replace` here. |
| `<argument> contains a stored license key, which is not repeated here: …` (`--license`, `license edit --name`) | A key was typed in the wrong place: take it out (`--license` and `license edit --name` take a name). If the value really contains it by chance, pass it another way (the commit instead of a branch, a group instead of a site) or rename it. Never ask for the key or read the license file. |
| `'<plugin>' takes no license: only wp-rocket does` (`--license`) | Drop `--license`. Nothing was built. |
| `error: a value starts with a dash and 'license': the option is '--license <NAME>', …` (exit 2) | A pasted `–license` (one long dash), also when it stands as another option's value (`-s –license …`), or a missing `<GIT_REF>`: type `--license` with two hyphens. With nothing missing (`… ./out –license reseller`) the error is `unexpected argument found`. A path that starts so: `./–license`. The same for `–no-license` (`… and 'no-license': the option is '--no-license', …`). |
| `error: a value has '--no-license' after white space or an invisible character: …` (exit 2; also `'--license'`) | A no-break space or a character that can't be seen was pasted with the option, so it became part of the argument before it. Type the space, and the option as an argument of its own. |
| `the default license is not stored any more (…): set one with …, or clear it with …` | The default names a license that is gone (removed by apvm 3.8.0). Ask the user which: `apvm license default <NAME>`, or `apvm license default --unset`. |
| `license file '….default' …`, `warn  the default license cannot be used: …` | The default's file can't be used; the licenses are not affected. Do what the message says (`chmod 600`, `apvm update`, run as its owner, set it again or `--unset`). A symbolic link or a folder in its place: remove it by hand, `--unset` refuses it as well. Then set a default only if the user wants one. |
| `Note: No --license given: a default license, if one is set, can't be used; …`, then an error about a license or its file | A WP Rocket build at a terminal uses the user's default license, but it can't be used, or apvm can't tell whether there is one. For a zip without a license: `--no-license`. Else repair what the error names, or pass `--license <NAME>`. Nothing was built. |
| `Cache error: a zip with a license must not get into the cache: the output directory '…' is in the cache directory '…'; …` | Pass an `[OUTPUT]` outside the cache directory (`apvm cache info` shows it). |
| `the license key can't be asked for: …` / `the license email can't be asked for: …` | No terminal: pipe the key with `--key-stdin`, pass `--email`. |
| `… is read-only: upgrade apvm to change it`                      | The inventory was written by a newer apvm. Reads work; run `apvm update` to edit it. |
| `cannot lock the inventory with <path>.lock: another process held it for 10 s` | Another apvm process is stuck holding the inventory lock (apvm adds: `edits hold the lock for milliseconds, so that process is likely stuck: stop it, then retry`). Nothing was written. |
| `server '<id>' or its sites changed while you were confirming; nothing was removed` | Another process changed the server, its sites or their groups during the `remove` prompt. Run the command again. |
| `Error: invalid site '<id>':` + one `--flag: …` line per problem | The listed `apvm site` flag values break a rule (see [references/sites.md](references/sites.md)); nothing was written. `'root' needs allow_root: true` is followed by `root needs --allow-root: pass it, or name another user in --run-as/--owner`. |
| `site '<id>' or its groups changed while you were confirming; nothing was removed` | Another process changed the site record or its group memberships during the `site remove` prompt. Run the command again. |
| `site '<id>' does not exist` (from `apvm group add`/`edit`) | A site named in `group add`, `--add` or `--remove` is not in the inventory (apvm adds `'apvm site list' shows the sites`). Nothing was written. |
| `group '<id>' does not exist` | No such group (apvm adds `'apvm group list' shows the groups`); also from `site add/edit --group` and `site list --group`. Create it with `apvm group add`. |
| `Error: invalid group '<id>':` + one `<ID>: …` / `--notes: …` line per problem | The group id or notes break a rule (see [references/sites.md](references/sites.md)); nothing was written. An empty `--notes ""` in `group edit` is followed by `to clear it: --unset notes`. |
| `group '<id>' changed while you were confirming; nothing was removed` | Another process changed the group's sites or notes during the `group remove` prompt. Run the command again. |
| `Error: Configuration error: could not determine the home directory: set HOME` | `HOME` is unset or empty and the user database has no home for the user. Nothing ran. Exit 1; `wp status`/`is-*` 2; `wp run` on one site 255. |
| `Warning: --ver ignored for '<plugin>' (version is embedded in source)` | The plugin's version is `Embedded` (source-only) and you passed `--ver`. Harmless: the source version is used. No current plugin is `Embedded`. |
| `Note: output directory '...' is ignored with --warm-cache`      | `--warm-cache` delivers nothing. Drop the `[OUTPUT]` arg, or use a normal build. |
| Build succeeds but artifact missing `Version: ...` line          | The variant was served from cache with a stale version; `apvm cache clean --project <name> --builds`. |

---

## Verification commands

```sh
apvm --version              # 3.10.0 (or current)
apvm list                   # registered plugins
apvm info <plugin>          # slugs, version requirement, variants (+ markers), family, tool deps
apvm config path            # config file location
apvm cache info             # cache size + per-project breakdown
apvm cache verify           # integrity check (exits 1 on issues)
```

---

## See also

- [references/git-refs.md](references/git-refs.md) — full git reference format
  guide (auto-detection, explicit prefixes, `tag:` / `release:` keyword refs).
- [references/json.md](references/json.md) — `--json`: rules, every command's
  document, `notices`, codes and exit statuses.
- [references/sites.md](references/sites.md) — setup (requirements,
  sudoers recipes, the WordPress user, multisite, OPcache), the site
  inventory, `apvm server`, `apvm site` (incl. `unlock`), `apvm group`,
  `apvm wp list`, `apvm wp status|is-installed|is-active`, `apvm wp
  install|activate|deactivate|uninstall|reset|delete`, `apvm wp ownership`
  and `apvm wp run` (flags, rules, output, their `--json` documents), run logs,
  every exit and error code.
- Source of truth: `crates/cli/src/main.rs`, `crates/cli/src/commands/*.rs`,
  and `crates/cli/README.md` in this repo.
- Always trust `apvm <command> --help` over this file when they disagree —
  the binary ships the live version.