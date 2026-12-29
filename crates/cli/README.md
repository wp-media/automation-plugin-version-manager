# APVM CLI

The command-line interface for the **Automation Plugin Version Manager**. Built with [Clap 4](https://docs.rs/clap/4) (derive API), it provides an ergonomic terminal experience with colored output, progress spinners via [indicatif](https://docs.rs/indicatif/0.18), and structured debug logging via [tracing](https://docs.rs/tracing/0.1).

This crate produces the `apvm` binary. All heavy logic is delegated to [`apvm-core`](../core/README.md) — the CLI owns only user interaction, default paths, input sanitization, and display.

## Commands

| Command     | Description                                                                 |
|-------------|-----------------------------------------------------------------------------|
| `build`     | Build a plugin from a git reference (PR, branch, tag, commit, release)      |
| `list`      | List all registered plugins                                                 |
| `info`      | Show details about a plugin (repo, slugs, variants, version, tools)         |
| `cache`     | Inspect and maintain the artifact cache                                     |
| `config`    | View or change configuration settings                                       |
| `container` | Show or remove the images apvm makes for builds in a container              |
| `license`   | Store WP Rocket licenses in a private file on this machine                  |
| `server`    | Manage the SSH servers of the site inventory, and test SSH to them          |
| `site`      | Manage the WordPress sites of the site inventory, and probe them over SSH   |
| `group`     | Manage the groups of sites of the site inventory (never connects to them)   |
| `wp`        | Plugins on the inventory's sites, over SSH (`list`, `status`, `is-installed`, `is-active`, `install`, `activate`, `deactivate`, `uninstall`, `reset`, `delete`, `ownership`, `run`) |
| `skill`     | Install or remove the apvm agent skill (Claude Code, other agents; project-local or global) |
| `update`    | Download and install the latest APVM release                                |
| `uninstall` | Remove the APVM binary from this system                                     |

## JSON Output

`--json` works on every command, before or after the subcommand: stdout holds one JSON document (`"schema": 1`), on success and on failure; progress, questions, warnings and `Error:` stay on stderr. Exit statuses do not change, except that a closed pipe never gives `141`. A question needs stdin and stderr to be terminals, else it is refused: pass `-y`.

```sh
apvm list --json | jq -r '.plugins[].name'
apvm --json cache verify | jq -e '.error == null and .ok != false'
```

Rules, documents, `notices`, codes: [`references/json.md`](../../.claude/skills/apvm-cli/references/json.md); those of `wp` and of the inventory's reads: [`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md). The tables below do not repeat the flag.

## Build Command

The `build` command is the primary command. It accepts a plugin name, a git reference, and optional flags.

```sh
apvm build <PLUGIN> <GIT_REF> [OUTPUT] [OPTIONS]
```

`<PLUGIN> <GIT_REF>`, `--ver`, `--variants`, `--no-cache`, `--license`, `--no-license`, `--trust-fork`,
`--container`, `--no-container`, `--repo`, `--uncommitted` and `--from-repo` are the source arguments `apvm wp install` shares to install a build on sites
(there `--variants` has no default). `--timeout` and `--step-timeout` are
`--build-timeout` and `--build-step-timeout` there.

### Arguments

| Argument    | Required | Default | Description                              |
|-------------|----------|---------|------------------------------------------|
| `<PLUGIN>`  | Yes      | —       | Plugin name (e.g., `backwpup`)           |
| `<GIT_REF>` | Yes      | —       | Git reference (see below)                |
| `[OUTPUT]`  | No       | `.`     | Output directory for build artifacts     |

### Options

| Option              | Short | Description                                                                |
|---------------------|-------|----------------------------------------------------------------------------|
| `--ver <VERSION>`   | `-v`  | Package version (BackWPup default: `9.99.99`; others: from source). Letters, digits, `.`, `_`, `+`, `-`, at most 64; not with `+apvm-` in it, which marks apvm's own entries in the cache |
| `--variants <LIST>` |       | Comma-separated variants (e.g., `free,pro-en`)                             |
| `--no-cache`        |       | Bypass the artifact cache for this build (still warms it unless `cache` is off in config; no effect with `--repo`/`--from-repo`, never cached) |
| `--warm-cache`      |       | Prime the cache without writing to `[OUTPUT]` (conflicts with `--no-cache`) |
| `--trust-fork`      |       | Build code that doesn't come from the registry repository's owner (other owners' fork PRs; `--repo` clones of another origin; `--from-repo` repositories of another owner) without asking |
| `--repo <DIR>`      |       | Build `<GIT_REF>` from a local clone instead of GitHub (never cached; conflicts with `--warm-cache`). See [Local repository builds](#local-repository-builds) |
| `--uncommitted`     |       | With `--repo`: add staged, unstaged and untracked (not ignored) changes on top of `HEAD` (requires `--repo`) |
| `--from-repo <OWNER/REPO>` | | Build `<GIT_REF>` from another github.com repository (never cached; not `release:`; conflicts with `--repo` and `--warm-cache`). See [Other GitHub repositories](#other-github-repositories) |
| `--license <NAME>`  |       | Put a stored WP Rocket license into the delivered zip (only `wp-rocket`; conflicts with `--warm-cache`). See [License in the zip](#license-in-the-zip) |
| `--no-license`      |       | Leave the [default license](#license-in-the-zip) out of the zip (any plugin; conflicts with `--license`) |
| `--container`       |       | Run the build commands in a throwaway container of Docker or Podman, with the lowest PHP the plugin supports. See [In a container](#in-a-container) |
| `--no-container`    |       | Build on this system though `container` is `true` in config (conflicts with `--container`) |
| `--timeout <SECS>`  |       | Stop the build when it takes longer in all (default 3600; 1 to 86400). See [Time limits](#time-limits) |
| `--step-timeout <SECS>` |   | Stop the build when one step takes longer (default 1800; 1 to 86400)       |
| `--verbose`         |       | Show full command output instead of spinner                                |

Each artifact's provenance is shown after a build (`built`, `cache`, or
`downloaded`), with a one-line `Source:` summary. Builds are served from the
cache when the resolved commit is already built; a partial request reuses the
cached variants and builds only the rest. `release:` downloads are cached too
(by tag): a repeated download is served from the cache, and requesting a new
asset downloads only the missing one. See [Config Command](#config-command)
for the `cache` / `cache-dir` settings.

git and the build tools (npm, composer, gulp) run non-interactively: their
output is captured and their stdin is closed, so a tool that would ask a
question takes its default or fails instead of waiting for an answer nobody
could see.

### The system's PHP

Composer picks libraries for the PHP it runs with. When that is not the plugin's
lowest one, the header `Requires PHP` of its main file at the commit built, the
build says so once on stderr, right before its commands, and goes on:

```text
⚠ This system builds with PHP 8.3, and wp-rocket supports PHP 7.4 or later: Composer may pick libraries that need the newer PHP, and then the plugin fails on sites with an older one.
⚠ This system builds with PHP 7.4, but wp-rocket needs PHP 8.0 or later at this commit: the build may fail, or the zip may lack what it needs.
⚠ wp-rocket supports PHP 7.4 or later, but its composer.json makes Composer pick libraries for PHP 8.2: the plugin may fail on sites with an older one.
```

A plugin can name the PHP that Composer picks libraries for, whatever runs it:
`config.platform.php` in its `composer.json`. If that is its lowest one or older, as
in BackWPup, a newer PHP on the system changes nothing there and is not told; the
third text is for one that names a newer PHP than its lowest one. An older PHP on the
system is always told, as it runs the build's scripts.

Only major and minor count (`8.3`). With `--json` it is a notice of kind
`php_differs`; `apvm wp install` also writes it to its run log (`advice: …`). A line
may follow that [recommends a container](#when-apvm-recommends-one).
Nothing is said when nothing is built (cache, release download), the plugin names
no such version, or `composer --version` (then `php --version`) does not tell
within 10 s.

### In a container

```sh
apvm build wp-rocket pr:12 --container      # this build
apvm config set container true              # every build; --no-container: not this one
apvm config set container-engine podman     # only this engine (default: Docker, else Podman)
```

The plugin's build commands run in a throwaway container; the system needs git and
Docker (Desktop, OrbStack, Colima, Engine) or Podman, but no PHP, Composer or npm.
The PHP in it is the lowest one the plugin supports (`Requires PHP` at the commit that
is built), so the zip runs on all sites the plugin is made for. Everything else stays on
the system: GitHub, the clone, your token, licenses, the cache, the delivery. All other
options work as without it.

**On Windows this is the recommended way to build**, for every plugin
([why, and how to set it up](../../README.md#builds-on-windows)).

```text
Building imagify from branch:develop
  Output: /home/me/out
  Reference: branch 'develop' @ 1784bab
Making the build image, once: about 90 MB to download, 370 MB of disk while it is made, 210 MB kept by docker (apvm container clean removes it)

Build complete: branch 'develop' @ 1784bab
  Commit:  1784bab
  Version: 1.2.3
  Container: PHP 7.4 (docker)
  …
```

**What it protects.** Nothing of your system is mounted, so a npm or Composer script
cannot read your files, environment, keys, apvm's token or its cache.

**What it does not.** A script in there can read the sources and send them out, reach the
internet, your local network, other containers and services on your machine (their open
ports; on macOS and Windows count on those that listen only on `127.0.0.1` too: sure with
OrbStack and Colima, most likely with Docker Desktop and a Podman machine; on a cloud server
probably its metadata service), and put anything into the zip, which then runs on your sites. So
untrusted code still asks first, and the question says this. It also gets what the
engine's own settings give to every container: a proxy's address, maybe with its password; with
Podman the `volumes`, `mounts` and `devices` of `containers.conf` and `mounts.conf` (untrusted
code is refused then, but for what looks like the container's own, above all your `/sys`, which
names your network devices, and, on NixOS or where Podman itself runs in a container, your `/dev/pts`
with the terminals that you open during the build: keep both out of these settings; on macOS,
Windows and with a remote Podman those files are also in the Podman machine or on the server). At `/dev/shm`, `/dev/mqueue`, `/run`, `/tmp` and `/var/tmp` none of
them gets in: `volumes` are ignored there, and with `mounts` the container does not start (`duplicate mount destination`: take that line out of
`containers.conf`). With a rootless engine it can see your user name in a path. The limits (4 GiB
of memory, 2 048 processes) are for accidents; there is none for the disk of the
engine, but a build ends when less than 1 GiB is free. Some engines cannot set them, such as a rootless
Podman without control groups (a Podman machine on Windows, a user without a systemd session): the build
warns and runs without them.

**A relay or proxy between apvm and Docker** may end a connection while a command still runs: socat does
after half a second, others when a step says nothing for a while, and so most likely does Windows' relay from
`127.0.0.1` to a Docker in WSL 2 (`DOCKER_HOST=tcp://127.0.0.1:…`). apvm then stops with `the connection to
the engine ended before the command did`, or with `the container ended during '…'` if the container's own
connection went first; nothing is delivered or cached. Use an `ssh://` address, or run
apvm where the engine runs.

- **The image** is made on the first build, from pinned images of Alpine and PHP, and told with its
  cost before the first byte. "Once" is per PHP version and until an apvm version changes the image:
  that one makes it again, and container builds remove the old one by themselves once it is a day old.
  [`apvm container`](#container-command) shows and removes them.
- **BackWPup** needs three private libraries. apvm fetches them on your system with its GitHub token,
  also for a `--repo` build, and copies them in with their history; the token stays outside, and
  Composer needs none of its own (on the system it does: `composer config --global
  github-oauth.github.com <TOKEN>`, as apvm does not hand its own to it). Without a token that can read
  them the build fails and names the repository; it also fails without a `composer.lock` that names
  GitHub's archive of each of them. Versions before 4.1.1 need other private libraries and cannot be
  built in a container. Untrusted code gets their default branches and tags only, and could send them out:
  the question says so, and a `⚠` line when the build starts.
- **Cache:** builds in a container and on the system are kept apart: neither is ever served for the
  other. A cached one asks no engine (`Container: yes`: the cache knows no more).
- **A release is only downloaded:** no container, engine or image for `release:…`, nor for a bare
  version (`5.6.8`) that has a release.
- **No engine that can be used:** the build fails and says why, also when a container is only
  the default: it is never built on the system instead.
- **apvm in a container itself** starts no other one: `--container` is refused; with
  `container true` it builds there (`Note: apvm runs in a container itself, so it builds here`).
- **Ctrl-C, a time limit or a killed apvm** end the container; the engine keeps nothing but images.
  After Ctrl-C or a kill the build's folder stays on your system, as that of a build without a container
  does: `<plugin>-…` in the temporary directory, with the checkout and, if it came while they were fetched
  or packed, the private libraries. Only you can read it (Linux, macOS). Delete it yourself.
- **An apvm before 3.10** does not know the two keys: it builds on the system, and its
  `apvm config set` or `unset` removes them from the file. The `Container:` line shows how a zip was
  built.

#### When apvm recommends one

Once per build at most, for the first of these reasons. It says so and goes on: it never
switches, asks or waits.

| A build on the system | Then apvm says |
|---|---|
| of [untrusted code](#git-reference-formats) | `Safer: add --container. The scripts then run in a container and cannot read your files, keys or token. They still reach the internet and your network, and the zip still holds this code.` In the question; after the refusal when nobody can be asked; before the build commands with `--trust-fork` |
| with [another PHP](#the-systems-php) than the plugin's lowest one | `To build with PHP 7.4, add --container (docker is ready).` After the warning |
| on Windows, of Imagify, which cannot be built there | `Add --container (docker is ready).` After the error |
| on Windows, of WP Rocket, which is packaged in another way there | `On Windows apvm packages wp-rocket in another way than on macOS and Linux, so building in a container is recommended: add --container (docker is ready).` |
| on Windows, of any other plugin | `On Windows, building in a container is recommended: add --container (docker is ready).` |

- Of `backwpup`, untrusted code would also get private libraries, so the advice adds `They also get the 3
  private libraries backwpup needs, with their history, and could send them out.`
- **Without a usable engine** it says instead:
  - installed, but stopped, slow or not yours to use: `add --container (docker is installed, but gave no usable
    answer in time: check that it runs)`
  - none, or a Podman before 4.0: `install Docker, or Podman 4.0 or later, and add --container`
  - the one in `container-engine` is missing: `install podman 4.0 or later, or choose no engine (apvm config unset
    container-engine), and add --container`
  - `docker` works with another engine: `install Podman 4.0 or later, or let docker work with Docker (DOCKER_HOST,
    docker context), and add --container`; with `docker` in `container-engine`: `let docker work with Docker (…), or
    choose no engine (…), and add --container`
- **The look for an engine** takes at most a second, once per command, and only when there is something to
  recommend. It asks the engine your settings name (`DOCKER_HOST`, the context, `CONTAINER_HOST`), so it may connect
  to another machine, or wake an engine that starts on demand (systemd's `docker.socket`, OrbStack).
- **Of `backwpup` it can recommend what then fails:** if your GitHub token cannot read its private libraries (or there
  is none), and for versions before 4.1.1, which have no container build. apvm does not check either
  before it recommends.
- **Not** with `--no-container`, for a plugin without such a build, where apvm runs in a container
  itself, or with an unknown `container-engine`. Nor when nothing is built (cache, release), but the
  question about a fork's PR comes before the look into the cache. About the PHP not
  if a container had the same one, or if `composer.json` names a newer one for Composer.
- `--json`: a notice `container_advice`, also of what the question said. `apvm wp install`: also in the
  run log (`advice: …`), unless it was refused before the plan.

#### In `apvm wp install`, and `--json`

- **`apvm wp install <PLUGIN> <GIT_REF>`** takes both options (refused with `--zip` alone) and follows
  the config. Its `Source` line ends with `; in a container`, for a version that may be a release (`backwpup 5.6.8`)
  `; in a container unless it is a release`; the run log's `build:` line with ` container yes` or
  ` container unless-release`. A config file that cannot be read stops the build, not the plan: a warning
  before it says why, with `--no-container` too (`--json`: `config_unreadable`), and without either option it says `; not known
  whether in a container` (log: ` container unknown`). apvm in a container itself refuses `--container` before any site is
  reached; the engine is asked when the build starts, and without a usable one no site is changed.

With `--json`: `container` is `{"php": "7.4", "engine": "docker"}`, both `null` from the cache, or
`null` for a build on the system; the notices are `container_image`, `container_not_nested`
and `container_advice`, and `build` for the warnings; errors
have the code `container_unavailable` or `container_failed`.

### Time limits

A build (or a warm) that takes longer than 1 hour in all, or 30 minutes in one
step (a lookup on GitHub, opening the `--repo` clone, the clone, the checkout, a
tool install, each build command, the downloads of a release; in a container also
making its image and copying in and out), is stopped:
`Error: The build was stopped: step 'npm ci' did not finish within 30 min (raise
it with --step-timeout <SECS>)`, or `… it did not finish within 1 h (raise it
with --timeout <SECS>)`, exit 1. Both take whole seconds, at most 86400 (24 h);
there is no "off". The build's limit also ends a step that has time left, so
raise both for a step that needs more than an hour. The build's processes are
killed and its temp workspace is removed; ignore zips it had already put in
`[OUTPUT]`. An optional tool that is not installed in time only warns. A build
that was delivered is never reported as stopped: writing it to the cache
afterwards has its own wait (60 s).

Time spent [waiting for another build](#identical-builds) counts for
`--timeout`.

Outside the limits: your answer to `[y/N]` (the build then starts with new
limits), and what comes before the build starts: asking `gh` for a token (at
most 10 s) and, while no cache exists yet, waiting for its lock (at most 10 s).
Opening the `--repo` clone comes before it too, so it does not use up the
build's `--timeout`, but it is stopped at both limits (e.g. on a dead network
mount: `step 'resolve the reference' did not finish within 30 min`). Time in
which apvm is suspended (Ctrl+Z) counts.

`apvm wp install <PLUGIN> <GIT_REF>` has options of its own for the same limits,
with the same values and defaults: `--build-timeout <SECS>` and
`--build-step-timeout <SECS>` (both need `<PLUGIN>`: refused with `--zip` alone).
They limit the build, and opening the `--repo` clone before it, never the work
on the sites. An install whose build is stopped changes no site and prints
`advice: raise the limit with --build-step-timeout <SECS>` (or
`--build-timeout`; with `--json` also as a `hint` notice). One whose `--repo`
clone was not opened in time prints `advice: the --repo directory did not answer
in time; check its disk or network mount` before that line.

### Identical builds

Builds of the same artifacts at the same time (plugin, version, commit and
variants; other terminals and processes too) run once: the others wait, then
take the files from the cache (`cache`, `Source: all from cache`). The spinner
says `Waiting for another build of …`; `--verbose` prints `[Waiting for another
build] …`. If that build fails or is stopped, one that waits takes over. A build
waits at most a quarter of `--timeout`, or `--step-timeout` if that is shorter
(15 min by default; for an install, of `--build-timeout`, or
`--build-step-timeout`); then it says so (`⚠ another build of … is still running
after 15 min; building it here too`) and builds in the time left. So a build
that needs more than three quarters of its `--timeout` can be stopped after a
full wait: raise it, or use `--no-cache`, which never waits. It does not wait
when there is a variant left that nobody builds.

This also holds for `--warm-cache` and `apvm wp install` (which waits before any
site is locked), but not for builds that are never cached (`--repo`,
`--from-repo`, another owner's fork, cache off) nor with `--no-cache`. A cache
shared by several users is not deduplicated between them, and on a network drive
it may not be: such builds run side by side.

### Git Reference Formats

The `<GIT_REF>` argument supports automatic detection or explicit prefixes:

**Automatic detection (no prefix):**

| Input     | Resolved as                                                |
|-----------|------------------------------------------------------------|
| `123`     | PR #123 (or branch if PR doesn't exist)                    |
| `#123`    | PR #123 (`#` stripped)                                     |
| `develop` | Branch name                                                |
| `v1.0.0`  | Tag (if exists) or branch                                  |
| `abc1234` | Commit SHA (7–40 hex characters)                           |
| `5.6.8`   | GitHub Release (if plugin supports releases), else tag/branch |

**Explicit prefixes:**

| Prefix             | Example              | Description                        |
|--------------------|----------------------|------------------------------------|
| `pr:`              | `pr:123`             | Force PR interpretation (forks, closed and merged PRs supported; built from `refs/pull/N/head`) |
| `branch:`          | `branch:main`        | Force branch interpretation        |
| `tag:`             | `tag:v1.0.0`         | Force tag interpretation           |
| `commit:`          | `commit:abc1234`     | Force commit interpretation        |
| `release:`         | `release:v5.6.8`     | Download from GitHub Release       |

The build header's `Reference:` line shows what was resolved, e.g. `PR #123
(branch: feature/x) @ abc1234`; a PR from a fork shows the fork's
`owner:branch`: `PR #1177 (fork: mauroTabsSpaces:develop) @ a219de9`.
A PR whose head repository belongs to the registry repository's owner
(`wp-media`; exact login, case ignored: `wp-media-x` doesn't match), e.g. a
GitHub Security Advisory temporary fork's PR or another `wp-media` repository,
is trusted: it builds without asking, with credential variables, and is
cached like a same-repo PR (its `Reference:` line still says `fork:`, and it is
still pinned to its resolved head). Any other fork PR, or one whose head
repository was deleted, is untrusted:
an untrusted fork PR build asks first, even when cached, before anything is cloned or run:
building it runs the fork's own npm/composer scripts with your permissions.
apvm prints `⚠  PR #N comes from a fork (owner/repo), not from <owner/repo>.`,
what that means and the commit, then `Build it? [y/N]` (default No; only `y`
or `yes` builds; on Unix, keys typed before this (or `--repo`'s) question is shown are
discarded, so a `y` typed ahead never answers it). A yes approves that commit for this run only: if the PR
moved meanwhile, `PR #N changed since you approved it (abc1234 → def5678);
run the command again`. Without a terminal (stdin or stderr redirected) it fails with `PR #N is from a
fork; re-run with --trust-fork to build it`; `--trust-fork` builds without
asking. An approved untrusted fork build runs without credential variables and is
never stored in the cache (a cached build of its commit is still served).
`--warm-cache` of an untrusted fork PR is therefore refused before any question, whatever
the cache holds: `Cache error: PR #N comes from a fork (owner:branch) not owned by
the registry owner; such builds are never cached, so there is nothing to warm:
build it instead`.
`apvm wp install <PLUGIN> <GIT_REF>` asks the same question when the build starts
(after the plan's confirmation, before any site is changed) or takes `--trust-fork`;
`-y` never approves it; declined or no terminal: `not_approved`, nothing changed.

Every PR (fork or not; open, closed or merged; branch deleted or not) is built
from GitHub's `refs/pull/<N>/head`, at the head commit resolved before cloning,
and HEAD is verified after checkout. A same-repo PR pushed to since it was
resolved builds its new head with a warning (`PR #N moved since it was
resolved; building its current head <sha>`); any fork PR (trusted or not) fails instead (`PR #N:
the fetched refs/pull/N/head doesn't contain resolved commit <sha> (the PR was
pushed to, or GitHub hasn't updated the ref yet); …`): only the resolved commit
is ever built.

### Local repository builds

`--repo <DIR>` builds from a local clone: `<GIT_REF>` is resolved there
(`HEAD`, `HEAD~2`, a branch, a tag, a SHA, `origin/x`; see
[git-refs](../../.claude/skills/apvm-cli/references/git-refs.md#local-repository-refs---repo)),
`pr:`/`release:` are refused. `<DIR>` may be any directory inside the clone
(relative to the current directory); its repository's root is used and shown:
`Reference: branch 'feature-x' @ abc1234 (local: /src/wp-rocket)`. The clone is
only read: the build runs in a private temp clone, without a GitHub token (but see
[BackWPup in a container](#in-a-container)), and
it must hold the plugin (`Local repository '<root>' is not a wp-rocket
repository: wp-rocket.php missing at the built commit …` otherwise). Local
builds are **never cached** (no lookup, reuse or store): the summary says
`Source: not cached (local build)`.

`--uncommitted` adds staged, unstaged and untracked (not ignored) changes on
top of `HEAD` (`<GIT_REF>` must resolve to `HEAD`'s commit), reported as
`⚠ Building with uncommitted changes: N modified (P MB patch), M untracked
files (U MB); this build is not reproducible and is not cached`. Untracked
symlinks, nested git repositories and changed submodules are skipped with a
warning, and so are files whose name says that they hold a license key,
untracked or staged: `*-licensed-*.zip` (any case, any folder; apvm's own
temporary `.apvm-licensed-*.tmp` too). A committed file with such a name is
built as committed, with a warning if it changed. Only the name counts: one
that you rename, unpack or commit is packed. Symlinks that resolve outside the
repository (or into `.git`) refuse the build, **committed ones included**; files
marked assume-unchanged or skip-worktree are built as committed (warning); only
committed `.gitattributes` rules apply to line endings.

**Trust:** building runs the clone's npm/composer scripts with your
permissions, so a clone that may not hold code of the registry repository's
owner asks first, like a fork PR, before anything is cloned or run: no `origin`,
an `origin` (after `insteadOf`) other than a `github.com/<owner>/*` repository
(any repository of the registry owner, e.g. `wp-media`, in any URL form:
HTTPS, `ssh://`, `git@github.com:`, `git://`), or a local branch at the built
commit that tracks a PR ref (even in an owner's repository: its PR refs may hold
outside forks' code) or a remote that is not such a repository (`gh pr checkout` of a fork PR sets up the second if the fork
is already a remote or the PR allows edits by maintainers, else the first; both
ask). apvm prints e.g. `⚠  /src/wp-rocket is not
a repository of wp-media on github.com (origin: https://github.com/jay23606/wp-rocket).`,
what that means and the commit, then `Build it? [y/N]`; a yes approves that
commit for this run (with `--uncommitted`: `HEAD`); if the ref moved meanwhile,
even to a trusted commit, it fails with `Local repository '<root>' changed since
you approved it (abc1234 → def5678); run the command again`. Without a terminal it fails
with `Local repository '<root>' <reason>; re-run with --trust-fork to build
it`; `--trust-fork` builds without asking. An approved untrusted build runs
without credential variables. Not detected (a heuristic, not a security
boundary): fork code fetched by hand without tracking, merged into another
branch, checked out as a detached `HEAD`, or an older commit of a PR branch. A
renamed GitHub repository with an old `origin` URL asks (false positive).

```sh
apvm build wp-rocket HEAD ./out --repo ~/src/wp-rocket
apvm build backwpup HEAD --repo . --uncommitted
```

Code on a non-GitHub remote: clone it yourself and build the clone with
`--repo` ([recipe](../../.claude/skills/apvm-cli/references/git-refs.md#building-from-other-sources)),
or install it on sites with `apvm wp install … --repo`.

### Other GitHub repositories

`--from-repo <OWNER/REPO>` builds the plugin from another github.com
repository, typically a GitHub Security Advisory temporary private fork (its
PRs and branches aren't reachable from the registry repository). Only
`OWNER/REPO` is accepted (no URL or host; one trailing `.git` dropped).
`<GIT_REF>` (`pr:N`, a branch, a tag or tag keyword, a commit) resolves in that
repository; `release:` refs are refused (another repository's release assets
are prebuilt files nobody reviewed). Output: `Reference: … (repo: <owner/repo>
as typed)`, `Build complete: … (repo: <GitHub's canonical name>)`, `Source: not
cached (other repository)`: such builds are never cached, and every checkout is
pinned to the resolved commit.

**Trust:** a repository owned by the registry repository's owner (`wp-media`,
decided from GitHub's canonical name) is trusted: no question. Any other
owner's asks first, before anything is cloned or run: `⚠  This build uses code
from <owner/repo>, not from <registry>.`, what that means and the commit, then
`Build it? [y/N]` (one yes also covers a fork PR inside it); declined: `Code
from <owner/repo> was not approved; nothing was built (--trust-fork builds it
without asking)`; without a terminal: `Repository <owner/repo> is not
<registry>'s own code; re-run with --trust-fork to build it`; moved after the
yes: `Repository <owner/repo> changed since you approved it (…); run the
command again`. Approved builds run without credential variables.

**Token:** git gets the token only when GitHub says the repository is private;
a private one needs a token that can read it (else `Repository '<owner/repo>'
was not found on GitHub: …`). Advisory forks were verified only with a `gh`
OAuth token (classic and fine-grained PATs unverified); per GitHub's docs,
publishing the advisory deletes its fork. Details:
[git-refs](../../.claude/skills/apvm-cli/references/git-refs.md#other-github-repositories---from-repo).

```sh
apvm build wp-rocket pr:3 ./out --from-repo <owner>/<repo>
```

### License in the zip

```sh
apvm license add reseller --email qa@example.test    # once; asks for the key
apvm build wp-rocket pr:12 ./out --license reseller  # ./out/wp-rocket-<version>-licensed-reseller.zip
```

`--license <NAME>` puts a [stored license](#license-command) into WP Rocket's
`licence-data.php` in the delivered zip, from any source (`--repo`, `--from-repo`,
a fork, `--no-cache` too). The header and the summary say `License: reseller`,
and a warning follows on stderr: `Warning: The zip holds the key of license
'reseller': do not share it.` An unknown name, another plugin or an unusable
license file is refused before anything is built. The name is then not repeated,
nor are refused arguments next to `--license` or `--no-license`: they may be the key. Any other value
that contains the key of a stored license (plugin, reference, output, `--ver`,
`--variants`, `--repo`, `--from-repo`; any case) is refused too, unrepeated: it would
show in the output, file names and the cache. If a branch or a folder contains it by
chance, use the commit or pull request, or another folder. A pasted `–license` or
`–no-license` (one long dash) that was taken for any value is refused unrepeated (exit
2; a path: `./–license`), and so is a value with either option after a space that was
pasted with it (a no-break or invisible one too). Otherwise, without a license, apvm
can't know a key and shows it like any text.

**The default license** ([`apvm license default`](#license-command)), if one is set, is
used without `--license` only when stdin, stdout and stderr are all terminals, and never
with `--json`. The build then starts with `Note: No --license given: the default license
'reseller' is used; --no-license leaves it out.`, and all else is as with `--license
reseller`, refusals included: a default that can't be used stops the build. Otherwise (a
pipe, `> file`, `$(…)`, a job without a terminal, `--json`) the zip has no license, and
a note on stderr says so (`--json`: notice `default_license_not_used`). `--no-license`
leaves the default out and silences the note. **Put it into scripts:** one started by
hand in a terminal may have all three. Plugins without a license and `--warm-cache`
ignore the default; `apvm wp install` never uses it.

- **The zip holds the key**, so whoever has it has the license. It is `0600` on
  Linux and macOS.
- **The cache never holds it:** the plugin is built and cached without a license, and
  only the delivered copy gets it. So any license, or none, reuses the same build.
  An output directory inside the cache directory is refused.
- **In a clone** (`.` is the default output), the zip is left out of later
  `--repo … --uncommitted` builds, with a warning, by its name only: renamed,
  unpacked or committed, it is packed, key included. Better deliver elsewhere.
- **On a site**, `WP_ROCKET_KEY` and `WP_ROCKET_EMAIL` in `wp-config.php` win over the
  file. On the first admin page after an install or a version change, WP Rocket checks
  the key and deletes the file (not on multisite).
- **Over the same version** (`--force`, often a PR's build) WP Rocket checks nothing: a
  site without a license stays unlicensed until WP Rocket's settings are saved, and so
  does one with a license of another email. With the same email, the new key is used at
  once, and the file stays.
- **A new version** on a site that has a license with the same email: the old key stays.
- **To start afresh**, install with `--if-installed reinstall`: it deletes WP Rocket's
  data, the old license included (on a multisite, only that of the site named).
- **To install it:** `apvm wp install -s shop wp-rocket pr:12 --license reseller`
  ([details](#wp-command)). Better than `--zip` with the built zip: that run log has the
  zip's SHA-256, and with the email and the same build, someone could guess the key from it.

### Special Keyword Refs

Instead of specifying an exact tag or release version, you can use keyword shortcuts that dynamically resolve to the latest or previous reference.

**Tag keywords** — tags are sorted by creation date ([`git tag --sort=-creatordate`](https://git-scm.com/docs/git-for-each-ref#_field_names)):

| Keyword                | Resolves to                                             |
|------------------------|---------------------------------------------------------|
| `tag:latest-stable`    | Latest tag excluding `-alpha`, `-beta`, `-rc` suffixes  |
| `tag:previous-stable`  | Previous stable tag                                     |
| `tag:latest`           | Very latest tag (including prereleases)                  |
| `tag:previous-latest`  | Tag right before the latest                             |

**Release keywords** — fetched from the [GitHub Releases API](https://docs.github.com/en/rest/releases/releases). Drafts are always excluded:

| Keyword                    | Resolves to                                              |
|----------------------------|----------------------------------------------------------|
| `release:latest-stable`    | Latest stable release (non-prerelease, non-draft)        |
| `release:previous-stable`  | Previous stable release                                  |
| `release:latest`           | Very latest non-draft release (including prereleases)     |
| `release:previous-latest`  | Previous non-draft release                               |

### Examples

```sh
# Build from a branch
apvm build backwpup develop -v 5.1.0

# Build from a PR
apvm build backwpup pr:123 -v 5.1.0

# Download from a specific GitHub Release
apvm build backwpup release:5.6.8

# Build from the latest stable tag
apvm build backwpup tag:latest-stable -v 5.1.0

# Download the latest stable release
apvm build backwpup release:latest-stable

# Build only specific variants
apvm build backwpup 123 -v 5.1.0 --variants free,pro-en

# Output to a specific directory
apvm build backwpup 123 -v 5.1.0 ./dist

# In a container of Docker or Podman, with the plugin's lowest PHP
apvm build wp-rocket pr:12 ./out --container

# Verbose output
apvm --verbose build backwpup 123 -v 5.1.0

# Embedded-version plugins (WP Rocket, Imagify): no -v needed, version is
# auto-detected from source and the artifact is named imagify-<version>.zip
apvm build imagify develop
apvm build imagify tag:v2.3.0
```

## List Command

```sh
apvm list
```

Displays all registered plugins with their repository and visibility (public/private).

## Info Command

```sh
apvm info <PLUGIN>
```

Shows detailed information about a plugin:

- Repository URL and GitHub owner/repo
- Default branch
- Whether it requires authentication (private)
- WordPress plugin slug(s) its builds install to (`Slug:` / `Slugs:`)
- Version requirement (`Required`, `Embedded`, or `Optional`)
- Default version (if any)
- Available variants with descriptions, each with its slug and, when variants
  share a slug, the marker that tells them apart (BackWPup `pro-de` / `pro-en`)
- Plugin family traits, for projects with several slugs (BackWPup free + pro)
- Required build tools (e.g., npm, composer, gulp, rsync, zip)

Example:

```sh
apvm info backwpup
apvm info wp-rocket
apvm info imagify
```

## Cache Command

Inspect and maintain the artifact cache (the `cache-dir`, default `~/.apvm/cache`).
These commands operate on the cache directly and work even when caching is
turned off (`cache false`).

```sh
# Usage totals and per-project breakdown
apvm cache info

# Remove cached entries; scope by kind, project, or age
apvm cache clean --dry-run                 # preview what would be removed
apvm cache clean --older-than 30d          # not used in the last 30 days
apvm cache clean --project backwpup        # one project
apvm cache clean --builds                  # builds only (keep release downloads)
apvm cache clean --releases                # release downloads only

# Verify cached files are intact (add --checksum to re-hash them).
# Exits non-zero when issues are found, so CI can gate on cache health,
# and names the gc that removes them.
apvm cache verify
apvm cache verify --checksum

# Remove what verify reports at the same depth — missing or resized files
# (--checksum: also same-size corruption) — plus orphan directories,
# leftover temp files and build lock files unused for a week. The next
# build caches removed entries again.
# (Removes only what apvm created; never follows symlinks.)
apvm cache gc
apvm cache gc --checksum

# Recover the cache database: reset a corrupt one in place (SQLite's full
# integrity check decides) or clear an unreadable one (a copy of either is
# kept), or rebuild a missing, empty or half-repaired one; then re-index the
# builds. Refuses (changing nothing) while a running build holds open a
# database file it can no longer read.
apvm cache repair

# Remove everything (prompts unless -y; a corrupt cache errors first)
apvm cache clear
apvm cache clear -y
```

**`--older-than`** accepts `m` (minutes), `h` (hours), `d` (days), `w` (weeks),
e.g. `12h`, `30d`, `2w`. An entry's "last used" time is refreshed on every cache
hit, so entries you keep building never age out. `--builds` and `--releases`
are mutually exclusive (omit both to clean everything). Invalid flags fail even
when nothing has been cached yet.

A directory is a cache only if it holds the cache database: a missing or empty
one is reported as empty and never written to. apvm creates a cache only in a
missing or vacant directory (nothing but OS metadata files such as
`.DS_Store`), and store-shaped data in a directory without the `.apvm.lock`
file every cache gets is someone else's, whatever its `apvm.db` holds — both
are refused, unchanged, since `gc` could otherwise delete that data.

Lookups check only presence and size, so a file corrupted without changing size
is still served from the cache until `apvm cache gc --checksum` removes it. `gc`
keeps files it cannot read and lists them, with any deletion that failed, on
stderr; that does not change its exit code.

When the cache is unusable during a build — a corrupt database, or a directory
that cannot be used — the build still succeeds without the cache and prints a
`⚠` warning with the reason. After `apvm cache repair` (for a corrupt cache),
builds use the cache again.

## Config Command

Manages the APVM configuration file (`~/.apvm/config.json`). It can hold a token, so a save makes it private (`0600` on Linux and macOS) wherever the system allows it, else `set`/`unset` warn on stderr that other users may read the token. If the file is hard-linked, its other names keep the old content.

```sh
# Show all current settings
apvm config

# Get a specific value
apvm config get token
apvm config get cache-dir
apvm config get cache
apvm config get container

# Set a value
apvm config set token ghp_xxxxxxxxxxxx
apvm config set cache-dir /path/to/cache
apvm config set cache false
apvm config set container true
apvm config set container-engine podman

# Remove a value (revert to default)
apvm config unset token

# Show config file path
apvm config path
```

**Available keys:**

| Key         | Description                                                                             |
|-------------|-----------------------------------------------------------------------------------------|
| `token`     | GitHub Personal Access Token                                                            |
| `cache-dir` | Base directory of the artifact cache                                                    |
| `cache`     | Whether the artifact cache is active — `true`/`false` (default `true`)                  |
| `container` | Whether `apvm build` and `apvm wp install` run the build commands [in a container](#in-a-container) unless `--no-container` is passed — `true`/`false` (default `false`). An apvm before 3.10 drops it, and the next one, when it saves the file |
| `container-engine` | The only engine to use, for builds and `apvm container` — `docker`/`podman` (default: Docker, or Podman if Docker cannot be used) |

Input values are sanitized before storage:

- **Token**: trimmed, validated against known GitHub token prefixes (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`). Unrecognized prefixes produce a warning but are still saved; a token that cannot be sent to GitHub (a line break inside, another control or a non-ASCII character) is refused.
- **Cache**, **Container**: accepts `true`/`false` (also `1`/`0`, `yes`/`no`, `on`/`off`, case-insensitive), normalized to `true`/`false`. Any other value is rejected.
- **Container engine**: `docker` or `podman`, in any case. Any other value is rejected.
- **Path**: expanded (`~` resolved), validated as absolute.

### Environment Variables

- **`APVM_CACHE_DIR`** — Overrides the artifact cache directory for the current invocation. Takes precedence over the config `cache-dir` and the default `~/.apvm/cache`, and is honored by both builds and the `cache` command. Useful for CI or local testing: point it at a throwaway directory so a run never reads from or warms your real cache.
- **`GITHUB_TOKEN`** / **`GH_TOKEN`** — Fallback GitHub token when none is in config.
- **`RUST_LOG`** — Enables logging (`debug`, `trace`, …) on stderr. Independent of `--verbose`, which shows the build commands' own output; while logging, the build spinner is hidden.
- **`APVM_INVENTORY`** — Uses another site inventory file instead of `~/.apvm/inventory.json` for the current invocation (see [Server Command](#server-command), [Site Command](#site-command), [Group Command](#group-command) and [Wp Command](#wp-command)). An empty value means the default.
- **`APVM_LICENSES`** — Uses another license file instead of `~/.apvm/licenses.json` for the current invocation (see [License Command](#license-command)). An empty value means the default.
- **`APVM_NO_UPDATE_CHECK`** — Set to any non-empty value to disable the automatic background update check and its notice (see [Update Command](#update-command)).

```sh
# Build against an ephemeral cache; your real cache is left untouched
APVM_CACHE_DIR="$(mktemp -d)" apvm build imagify develop ./out
```

## Container Command

What apvm keeps in Docker or Podman for builds [in a container](#in-a-container).

```sh
apvm container                    # = apvm container status: the engine, apvm's images, their sizes
apvm container clean --dry-run    # preview what would be removed
apvm container clean              # remove apvm's images, leftover containers and volumes
```

**Engine:** the one that [`container-engine`](#config-command) names; else Docker, or Podman if
Docker is not installed or cannot be used. One engine is looked at, the output names it, and the
other one if that is installed too, with the reason if Docker was asked and cannot be used. `status`
makes nothing and exits 0 also without an engine, telling why there is none; `clean` fails then (exit
1). Both fail with a config file that cannot be read or names another engine.
To clean the other one: `apvm config set container-engine podman`, then `apvm container clean`.
Never used: a Podman before 4.0, which lacks options that keep a build apart from your machine; and a
`docker` that works with another engine, such as Podman's service (`DOCKER_HOST`, Podman Desktop's
"Docker compatibility"), as Podman takes those options from its own program only.
For a remote engine both print its address, without the user, or `Address: unknown, it may be another
machine's` when Podman does not tell for sure: `clean` removes there, without asking. A build tells it
with `--verbose` (`Preparing the container (podman at ssh://…, PHP 7.4)`): the sources go there.
An engine that hangs is given up (10 s to answer at all). Inside a container no engine is asked.

**`clean` removes,** and names, every image of apvm's (label `dev.apvm.image`, name
`localhost/apvm-build:<hash>-…`), also those of other apvm versions, their downloads left by an
interrupted making, containers of apvm's that ended (label `dev.apvm.container`, name
`apvm-build-…` or `apvm-image-…`), and volumes that lost their container over an hour ago (Docker,
restarted in the middle of a build). An image's size does not count the base it stands on. One that
an image of yours has too (your own tag, or built on it) frees nothing, and the output says so.
The next build in a container makes its image again.

**It leaves,** and says why: containers of a running apvm, an image that any container uses
(the user's own too) with its base, and what an apvm may just be making (images without a
name, or a base alone, younger than 10 minutes); and what the engine did not remove, a volume
too, with its words. Your own containers, volumes, build cache and images stay, also what you
made of apvm's with `docker commit` or `FROM` one, with a name or without. One kind cannot be told from
apvm's, and goes unless a container uses it: **a pinned `alpine` or `php` pulled by its digest and never
tagged.** A tag keeps it. A build that starts in the same moment may fail for its missing image: run it again.

`apvm uninstall` tells when such images stay (it asks for 5 s at most), with the engine's
`image rm` command that removes exactly those when apvm is gone.

## License Command

Stores WP Rocket licenses in one private file, `~/.apvm/licenses.json` (or `APVM_LICENSES`). `apvm build wp-rocket … --license <NAME>` [puts one into the zip](#license-in-the-zip), `apvm wp install … --license <NAME>` into the plugin it installs; Node.js takes [`license`](../napi/README.md#licenses).

```sh
# Asks for the key without showing it (and for the email without --email)
apvm license add reseller --email qa@example.test

# Scripts: the key from a pipe, as one line
apvm license add reseller --email qa@example.test --key-stdin < key.txt

# Change the email, the key (asked for; scripts: --key-stdin) or the name; the rest stays
apvm license edit reseller --email new@example.test
apvm license edit reseller --new-key
apvm license edit reseller --name agency

# Names and emails of all; one with its file (exit 1 when not stored); remove one (asks unless -y)
apvm license list
apvm license show agency
apvm license remove agency

# The license builds at a terminal use without --license: set it, show it, clear it
apvm license default reseller
apvm license default
apvm license default --unset
```

- **Name** (`reseller`): your own label, to tell your licenses apart; not a type of license. 1 to 64 lowercase letters, digits, `.`, `_` and `-`, starting with a letter or digit.
- **Key:** exactly 8 letters, digits, `_` or `-`. It is never printed, not even masked, and no option takes it: arguments end up in the shell history and in `ps`. For the same reason a refused argument, or an unknown name, is not repeated in the error: it may be the key.
- **Changing:** `edit` takes at least one of `--email`, `--name`, `--new-key` and `--key-stdin`, and says what changed (`Updated license 'agency' (was 'reseller'): name.`). A new name that another license has, or that contains a stored key, is refused. `add --replace` sets email and key at once.
- **Changing and removing** are refused (`inventory_changed`) when the license changed while you answered.
- **Default:** `default <NAME>` makes a stored license the one `apvm build wp-rocket` uses without `--license`, [on a terminal only](#license-in-the-zip); it says where it counts. **Put `--no-license` into scripts.** `apvm wp install` and Node.js never use it. It follows a rename (`It stays the default license.`) and `add --replace`, and ends when the license is removed, which `remove` says. `list` has a line `Default: reseller`, `show` a row `default  yes`. Nothing else makes a license the default. `default` exits 0 also when there is none.
- **A default that can't be used** (its file broken or open to others, or its license removed by apvm 3.8.0) stops `apvm build wp-rocket` at a terminal and is an error of `default`; the other `license` commands only warn (`warn  the default license cannot be used: …`), and `show` then says `default  unknown` if it can't tell. A change drops a default whose license is gone (`warn  the default license was not stored any more, so there is none now`), but leaves a file that can't be used alone.
- **File:** `0600` on Linux and macOS (on Windows as private as your profile folder). A symbolic link, a file others can read, another user's (root may read it), or a broken one is refused, never repaired. Any program that runs as you can read it. The default's name is in a second file beside it, `<file>.default`, under the same rules.
- **Containers and WSL:** on a mounted folder without file modes (WSL's `/mnt/c`), or one of another user, the file is refused. Point `APVM_LICENSES` at a file elsewhere, e.g. `APVM_LICENSES=/home/app/licenses.json` in a container that runs as `app`.
- **At the key's prompt** Ctrl-C ends apvm as usual; Ctrl-Z does not suspend it, but makes the key an invalid one. Should another process kill apvm there (SIGTERM, a closed session), the terminal may not show what you type: `stty sane` repairs it.

## Server Command

Manages the SSH **servers** of the site inventory (`~/.apvm/inventory.json`,
or `APVM_INVENTORY`) and the SSH **defaults** every server inherits. Only
`test` and `add` connect (read-only: they log in and run `id` and
`command -v`); the other subcommands read or edit the file only. The inventory
itself (format, validation, locking, atomic `0600` writes) lives in the
[`apvm-sites`](../sites/README.md) library; the CLI adds the flags, the
confirmation, and the rendering.

```sh
# Default SSH settings every server inherits (no flags: show them)
apvm server defaults --user deploy --key ~/.ssh/id_ed25519 --connect-timeout 20
apvm server defaults --jump bastion.example.com --known-hosts ~/.ssh/apvm_known_hosts
apvm server defaults --unset connect-timeout,jump
apvm server defaults --json

# Servers (<HOST> may be an ~/.ssh/config alias)
apvm server add eu-1 --host 203.0.113.10 --user ubuntu --name "EU VPS"
apvm server add behind --host 10.0.0.5 --jump bastion.example.com
apvm server add later --host 198.51.100.7 --no-test   # save without connecting
apvm server test eu-1 [behind…] [--trust-new-host-key]
apvm server edit eu-1 --port 2222 --unset name
apvm server list
apvm server show eu-1              # record + effective SSH settings and their source
apvm server remove eu-1 [--cascade] [-y]
```

| Subcommand | Flags |
|------------|-------|
| `defaults` | the SSH flags (`--key` is the one main key), `--ssh-binary`, `--unset <FIELD>` (repeatable or comma-separated) |
| `add <ID>` | `--host` (required), the SSH flags, `--name`, `--notes`, `--no-test` or `--trust-new-host-key` |
| `edit <ID>` | `--host`, the SSH flags, `--name`, `--notes` and `--unset <FIELD>`; at least one change; never connects |
| `test <ID>…` | `--trust-new-host-key` |
| `list`, `show <ID>` | none |
| `remove <ID>` | `--cascade` (also remove its sites; they leave their groups), `-y`/`--yes` |

The SSH flags are `--user`, `--port`, `--key`, `--connect-timeout`, `--jump`,
`--known-hosts`, `--ssh-config` and `--multiplex`/`--no-multiplex`; a
server's own value wins over the default. `--unset` takes the flag's name
(`--unset key,jump`); the host cannot be unset.

Behavior:

- Every change is one locked read-modify-write, so concurrent `apvm`
  processes never lose each other's edits; a refused change writes nothing,
  and a change that changes nothing writes nothing.
- Refused values exit 1 and name the flag you typed, one problem per line
  (`--port: must be between 1 and 65535`); an empty value in `edit` or
  `defaults` adds `to clear it: --unset <field>`. Argument errors (clap)
  exit 2.
- A relative `--key`, `--known-hosts`, `--ssh-config` or `--ssh-binary` (with
  a path separator) is saved with a warning, since ssh would resolve it from
  wherever apvm later runs; only a value the command changes is warned about.
- An inventory file that does not parse or breaks a rule fails every command
  with its located problems (`servers[1].host: …`) and is never rewritten. One
  written by a newer apvm is read-only: reads warn, changes fail.
- `remove` asks for confirmation unless `-y`; without a terminal on stdin it
  fails instead of asking (pass `-y` in scripts). It is refused while sites
  use the server unless `--cascade`, and refused (`inventory_changed`) when
  the server, its sites or their groups change while you answer.
- `test` (and `add`, unless `--no-test`) logs in through the system OpenSSH
  client (`BatchMode`, strict host keys, connections shared per server in
  `~/.apvm/ssh-mux`) and shows the login user, its groups and where `sudo`,
  `runuser`, a checksum tool and `wp` are. A failure shows `✗ <code>:
  <message>` (`ssh_host_key_unknown`, `ssh_auth_failed`, `ssh_unreachable`,
  …) and what to do (`--trust-new-host-key` once the fingerprint is checked;
  the `ssh-keygen -R` for a changed key, never for a revoked one). `test`
  exits 1 when any server failed. When `add`'s test
  fails, it asks whether to save anyway; without a terminal it saves
  nothing (exit 1, pass `--no-test`). Details:
  [`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md).

## Site Command

Manages the **WordPress sites** of the site inventory: the server each one is
on, its WordPress root, and how apvm will work on it. Only `test`, `add`
and `unlock` connect (`test`/`add` probe sites read-only; `unlock` removes
a stuck site lock); `remove` only edits the inventory.

```sh
apvm site add shop --server eu-1 --path /var/www/shop --url https://shop.example.com
apvm site add legacy --server eu-1 --path /srv/legacy \
  --wp-cli "/usr/bin/php8.3 /opt/wp-cli.phar" --run-as login
apvm site edit shop --owner ftpuser:www-data --ownership check --unset url
apvm site list [--server <ID>]… [--group <ID>]…
apvm site show shop              # record + effective settings and their source
apvm site remove legacy [-y]
apvm site test shop [-s <ID>]… [-g <ID>]… [--server <ID>]… [--all-sites] [-j 8]
apvm site unlock shop [-y]       # show the lock's holder, ask, remove that lock
```

| Subcommand | Flags |
|------------|-------|
| `add <ID>` | `--server` and `--path` (required), the site flags, `--group <ID>` (joins existing groups; repeatable or comma-separated), `--no-test` or `--trust-new-host-key` |
| `edit <ID>` | `--server`, `--path`, the site flags, `--group` (joins, never leaves), `--unset <FIELD>`; at least one change; never connects (`site test` checks the result) |
| `list` | `--server`, `--group` (filters: any listed server and any listed group) |
| `show <ID>` | none |
| `remove <ID>` | `-y`/`--yes` (it also leaves its groups) |
| `test` | `[<ID>…]`, `-s`/`--site`, `-g`/`--group`, `--server`, `--all-sites` (at least one; a union in inventory order), `--trust-new-host-key`, `-j`/`--jobs <N>` (1–32, default 4; at most 4 per server) |
| `unlock <ID>` | `-y`/`--yes`: shows the holder (`held by 'qa@laptop' (uid 33, pid 42, 'activate') since …`), asks (without a terminal `-y` is required), then removes only that lock, as the identity: by its token, or a damaged one by its inodes, size and an age over a minute; no lock: exit 0; an entry that is not the identity's lock directory: refused before asking; it and a lock replaced meanwhile are left alone, exit 1 (`site_locked`) |

The site flags are `--url`, `--wp-cli "<CMD>"` (split at whitespace: one
program, or a PHP interpreter with `-n`/`-q` and the WP-CLI script),
`--run-as auto|login|<USER>`, `--owner auto|<USER>[:<GROUP>]`,
`--ownership mirror|check|off` (a foreign owner is reported with one
gated command an administrator runs as root only while no process of another account can write there: stop PHP-FPM or the web server, cron/WP-Cron, and FTP/SFTP sessions of the site's users; apvm never
runs `chown` as root, since a root `chown -R` is racy against the site's
own code; the deprecated `mirror-root` is still accepted, acts as
`mirror`, is not listed, and `site add/edit/show` warn about it),
`--plugins-dir`, `--allow-root`
(needed for `root` in `--run-as`/`--owner`), `--tmp-dir`, `--timeout`,
`--wp-user <LOGIN|EMAIL|ID>` or `--no-wp-user` (the WordPress user plugin
changes act as; unset, apvm picks an administrator on every run;
`--wp-user false` is the login `false`, `--no-wp-user` stores `false` = none),
`--name` and `--notes`. Remote paths must be absolute. Everything else
behaves as in `server`: one locked change, refused input named by flag
(`--wp-cli[1]: …` for a token), the `--unset` remedy for empty values, and
a removal re-checked under the lock
(`inventory_changed` when the site or its groups change while you answer).
`test` (and `add`, unless `--no-test`) probes each site read-only (plan
§6.2): the login user, the plugins directory's owner, group and mode, the
identity WP-CLI runs as (`sudo -n -u <owner> -g <group>`, `runuser`, or the
login user) checked with WP-CLI's exact command shape, WordPress's version,
PHP, multisite and `siteurl`, the WordPress user (`WordPress user  admin (#1,
picked)`; none eligible is the warning `wp_user_missing`, an unusable
`--wp-user` the failure `wp_user_invalid`), and what the identity can write. A failure
names its code and fix (the sudoers line to add, `--plugins-dir`,
`--wp-cli`, `--path`, the host key steps of `server test`); host keys follow
`server test`'s rules, and so do the exit codes and the save-anyway question
on `add`.
`--group` needs an existing group (`apvm group add`).

## Group Command

Manages **groups**: named lists of sites, for targeting several at once. It
never connects (no SSH); removing a group, or a site from one, keeps the
sites.

```sh
apvm group add qa shop blog --notes "release candidates"
apvm group edit qa --add api,ftpsite --remove blog
apvm group edit qa --unset notes
apvm group list
apvm group show qa
apvm group remove qa [-y]       # its sites stay
```

| Subcommand | Flags |
|------------|-------|
| `add <ID> [<SITE>…]` | `--notes` |
| `edit <ID>` | `--add <SITE>`, `--remove <SITE>` (repeatable or comma-separated), `--notes`, `--unset notes`; at least one change |
| `list`, `show <ID>` | none |
| `remove <ID>` | `-y`/`--yes` |

Every named site must exist (the first unknown one fails with `site '<id>'
does not exist`, and nothing is written); a repeat counts once, adding a
member or removing a non-member changes nothing, and new members go last.
One site in both `--add` and `--remove` is refused. Removing a site (`site
remove`, `server remove --cascade`) takes it out of every group in the same
change. Everything else behaves as in `server`: one locked change, the
`--unset` remedy for an empty `--notes`, and a removal re-checked under the lock (`inventory_changed` when the group
changes while you answer).

## Wp Command

Works on the plugins of the inventory's sites over SSH, as each site's
identity (the probe of `site test`). `list`, `status`, `is-installed` and
`is-active` are read-only; `install`, `activate`, `deactivate`,
`uninstall`, `reset` and `delete` change plugins; `ownership` checks (and
with `--fix` repairs, never as root) plugin files' owner, group and group
bits; `run` runs any WP-CLI command. Server requirements, the sudoers
rules (FTP-owned sites included), the WordPress user, multisite and the
OPcache note: [setup](../../.claude/skills/apvm-cli/references/sites.md#setup--requirements-sudo-wordpress-user);
run logs, every exit and error code: same reference.

```sh
apvm wp list -s shop                              # every plugin, variants annotated
apvm wp list -g qa backwpup-pro                   # one plugin on a group's sites
apvm wp list --all-sites --project backwpup --json
apvm wp list --server eu-1 --status active -j 8
apvm wp status -g qa backwpup-pro --expect active --variant pro-en --version 5.7.7
apvm wp is-active -s shop backwpup-pro --quiet && echo "pro is active"
apvm wp activate -g qa backwpup-pro -y            # switches an active backwpup off first
apvm wp deactivate -s shop broken-plugin --no-load
apvm wp uninstall -g qa backwpup-pro -y           # deactivate, then data + files
apvm wp reset -s shop backwpup --activate -y      # data only, then active again
apvm wp delete -s shop --all --exclude akismet --dry-run
apvm wp install -g qa --zip child.zip --zip parent.zip --activate   # parent activated first
apvm wp install -s shop --zip backwpup-pro.zip --force -y           # replace files, data kept
apvm wp install -g qa backwpup 123 --variants pro-en --activate     # build PR 123 once the plan is confirmed (or needs none) and a site acts
apvm wp install -s shop wp-rocket pr:9172 --trust-fork -y          # a fork PR, unasked (scripts, CI)
apvm wp install -s shop wp-rocket HEAD --repo ~/src/wp-rocket       # a local clone (never cached)
apvm wp install -s shop wp-rocket pr:3 --from-repo <owner>/<repo>   # another GitHub repository (never cached)
apvm wp install -s shop wp-rocket pr:12 --license reseller --activate   # with a stored license
apvm wp install -s shop wp-rocket pr:12 --container                 # built in a container
apvm wp ownership -s ftpsite backwpup-pro --fix   # chgrp/chmod as the site's identity
apvm wp status -g qa backwpup-pro --ownership     # assert ownership (exit 1 if not)
apvm wp run -s shop -- option get siteurl         # WP-CLI's raw output and exit code
apvm wp run -g qa -y -- cache flush               # may write: asks, or -y
```

| Subcommand | Flags |
|------------|-------|
| `list [<SLUG>…]` | targets (at least one): `-s`/`--site`, `-g`/`--group`, `--server` (repeatable or comma-separated), `--all-sites`; `--project <NAME>` (not with slugs), `--status active\|active-network\|inactive\|must-use\|dropin`, `-j`/`--jobs <N>` (default 4, 1–32) |
| `status` | targets; exactly one of `<SLUG>…`, `--project <NAME>`, `--all [--exclude <SLUG>,…]`; `--expect installed\|absent\|active\|active-network\|inactive`, `--version <VERSION>`, `--variant <VARIANT>`, `--ownership`, `-j`/`--jobs <N>` |
| `is-installed <SLUG>…` | targets; `--quiet` (prints nothing; not with `--json`) |
| `is-active <SLUG>…` | targets; `--network` (network-active only), `--quiet` |
| `install` | targets; SOURCES, at least one: `<PLUGIN> <GIT_REF>` (as `build`) with `--variants <V>,…` (required for a plugin with several), `-v`/`--ver <VERSION>`, `--no-cache`, `--license <NAME>` or `--no-license`, `--repo <DIR> [--uncommitted]` or `--from-repo <OWNER/REPO>`, `--trust-fork`, `--container` or `--no-container`, `--build-timeout <SECS>`, `--build-step-timeout <SECS>`, and/or `--zip <FILE>` (repeatable); `--if-installed fail\|skip\|replace\|reinstall` or `--force` (= `replace`); `--activate [--network] [--keep-siblings]`, `--no-health-check`, `--allow-file-mods`; RUN |
| `activate` | targets; PLUGINS (as `status`); `--network`, `--keep-siblings`, `--no-health-check`; RUN: `--dry-run`, `-y`/`--yes`, `-j`/`--jobs <N>`, `--lock-wait <SECS>` (default 60, 0–86400) |
| `deactivate` | targets; PLUGINS; `--no-load`; RUN |
| `uninstall` | targets; PLUGINS; `--allow-file-mods`; RUN |
| `reset` | targets; PLUGINS; `--activate [--keep-siblings]`, `--allow-file-mods`; RUN |
| `delete` | targets; PLUGINS; `--allow-file-mods`; RUN |
| `ownership` | targets; PLUGINS; `--fix`; RUN |
| `run -- <WP-CLI ARGS>…` | targets; `--timeout <SECS>` (1–1500), `-y`/`--yes`, `-j`/`--jobs <N>`, `--lock-wait <SECS>`; WP-CLI's arguments after `--`, verbatim |

Each site is probed, then `wp plugin list` runs with plugins skipped, then
the shown plugins' variant markers are checked (`grep -F` as the identity,
regular files only):
BackWPup shows `(free)`, `(pro-de)`, `(pro-en)`, or `(pro-?)` when the
markers do not tell (a check that cannot read its file is also a warning).
Connection failures are retried twice (1 s, 3 s). The
report is one `SITE PLUGIN STATUS VERSION NAME` table, a `✗ <site>:
<code>: …` line per site that could not be listed with a `diagnose:` line
(`apvm site test <site>` for SSH, sudo and probe codes, else the run log),
and `N of M sites
listed; K failed. Log: <path>`; the run log is
`~/.apvm/logs/sites/<UTC time>-list.log` (`0600`, newest 50 kept; for
every `wp` command, a later run of the same command in the same second
gets `<UTC time>-<command>-2.log`, `-3`, … up to `-100`). Exit 1
when any site could not be listed (the others are still shown), 2 for
invalid arguments. Full reference:
[`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-list--plugins-on-sites).

`status` shows one row per site × plugin, absent ones included
(`--project`: its installed slugs, or all of them `absent` when none is;
`--all`: every regular plugin; `--exclude` needs `--all`), as `SITE
PLUGIN STATE VERSION VARIANT CHECK`. With `--expect` (`active` includes
`active-network`), `--version` (exact) or `--variant` (a known variant;
`pro-?` cannot be checked) it is an assertion: **exit 0** every row met,
**1** only when a row is definitively not met, **3** nothing not met but
a row or site could not be checked (unreachable, `pro-?`, a plugin
`--all` cannot select, an ownership check that cannot tell); an
unreachable site is never "not installed". `--ownership` also checks each
installed plugin's files (report only): a mismatch is not met, and
`o+w` entries (`warn:`) and the administrator commands a foreign owner
needs follow the table with their precaution.
Refusals before connecting (bad arguments, unknown targets, project or
variant, an unreadable inventory) exit **2**. A plain query exits 0, or 3
if anything could not be read. `is-installed` = `status --expect
installed`, `is-active` = `status --expect active` (`active-network` with
`--network`); `--quiet` prints nothing, not even the update notice.
Full reference:
[`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-status--is-installed--is-active--assertions).

`activate` and `deactivate` plan first (probe + `wp plugin list` per
site; the plan is printed), ask when needed (a BackWPup free/pro switch;
without a terminal `-y` is required), then per site take the site lock
(`--lock-wait`, then `site_locked` with an `unlock:` line that says what to
check before `apvm site unlock`) and run each step in its own WP-CLI
process as the site's WordPress user, verified by re-reading the plugin
list. `activate` follows `Requires Plugins` order and, unless
`--no-health-check`, checks after each activation that WordPress boots
(`wp option get siteurl` with plugins loaded): a failure is
`health_check_failed`, the plugin stays active and the result prints
`recover: apvm wp deactivate <slug> -s <site> --no-load` (`--no-load`
skips loading it, so its deactivation hook does not run). Activating
`backwpup-pro` while `backwpup` is active switches `backwpup` off first
(not turned back on if the activation fails); `--keep-siblings` keeps
both. Results: `✓ shop  backwpup-pro  done  backwpup switched off ·
activated · boots`; exit 0 when every item is done, no-op or skipped,
else 1 (`--dry-run`: 1 when anything is blocked). Full reference:
[`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-activate--deactivate--change-plugins).

`uninstall` (data + files), `reset` (data and translations; files kept)
and `delete` (files; data kept) always ask first and remove in two
phases: active targets are deactivated first, each verified, then `wp
plugin uninstall [--skip-delete]` or `wp plugin delete` runs in a process
that did not load the plugin, so its uninstall routine runs (WP-CLI's own
`--deactivate` loads it first). `uninstall` and `delete` (not `reset`)
check the plugin folder's owner and group: at plan time a foreign owner
blocks the item before anything runs (`ownership_unfixable`, with the
gated command an administrator can run), and right before the removal a
wrong group is repaired without root. A sibling sharing data is never touched; the plan notes
whether that data is kept (sibling active) or removed. `reset --activate`
activates again (restores an active plugin; an inactive one switches an
active sibling off unless `--keep-siblings`). Sites that set
`DISALLOW_FILE_MODS` block all three (`file_mods_disallowed`) unless
`--allow-file-mods`. On a multisite, pass 1 also deactivates the plugin
on each other site that activated it on its own (`deactivate on site 2
(<url>)`, run with that site's `--url` and verified), and right before
the removal reads the network again (a site that activated it since the
plan: `state_drifted`, nothing removed); a network-only plugin is always
activated with `--network`, and `activate --network` (or `install
--activate --network` under `replace` / `reinstall`) widens a site
activation. A switch beyond this site (a network-active sibling, or a
network activation's sibling on other sites, switched off there too)
asks `network_switch`; a network activation reads its switched siblings
again first (active since: `state_drifted`, nothing activated). Full
reference:
[`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-uninstall--reset--delete--remove-plugins).

`install --zip` inspects each zip locally first (one top-level folder =
the slug, a `Plugin Name` header, size and bomb limits; a refused zip is
`package_invalid`, exit 1, before any site is reached) and lists it under
`Packages` (slug, variant, version, file, warnings; the run log records
each package with its SHA-256). Per site, under the
lock, every package is uploaded to a private staging directory (hashed
as it streams: a zip changed since its inspection is `package_invalid`)
and verified (SHA-256, or size with a `no_checksum_tool` warning) before
the first step, then installed with `wp plugin install <staged> [--force]`,
verified (main file and version), owned like the plugins directory and,
with `--activate`, activated in `Requires Plugins` order with a boot
check; the staging directory is removed. Where the plugin is installed:
`--if-installed fail` (default: `blocked` `already_installed`), `skip`,
`replace`/`--force` (files; data and active state kept) or `reinstall`
(data and files; re-activated if it was active); the last two and a
sibling switch ask first, a fresh install does not. The plan reads the
variant of an installed plugin it replaces (`replaces pro-de 5.7.6 →
pro-en 5.7.7`) and names versions (`install 1.2.0`, results `installed
1.2.0 · activated · boots`, `replaced 1.0 → 2.0 · active`). A zip whose `Requires
PHP`/`Requires at least` the site does not meet is `blocked`
(`requirements_unmet`); `DISALLOW_FILE_MODS` blocks unless
`--allow-file-mods`. A plan that gains a confirmation reason once bound
asks again. On a multisite a reinstall that restores a site activation
from a network-only package re-activates it network-wide (warning
`network_only_restore`, confirmation reason `re-activates a plugin
network-wide`) and leaves other sites' own activations off (note).

`install <PLUGIN> <GIT_REF>` installs an apvm build (alone or with
zips): the variant rules are checked before any site from apvm's
registry alone (`--variants` required for BackWPup; `pro-de,pro-en` is
`variant_conflict`, as is a `--zip` of a slug the build installs), and so is
whether this platform can build the plugin (Imagify on Windows only [in a
container](#in-a-container)); the
output starts with `Source   backwpup pro-en · PR #123 (built after
confirmation; cache used when possible)`, and the plan installs the slugs
the builder declares. The build (cache-aware, shown like `apvm build`: header,
spinner or `--verbose` output, `Reference:`, `Build complete` summary
with `Source:`; on stderr with `--json`) runs only after the
confirmation and only when a site runs a step, never with `--dry-run`;
only then are the config, token and cache touched; its zips live in a
private temp dir until the apply ends. A failed build changes nothing
(`build_failed`; `build_timed_out` when it reached a [time
limit](#time-limits): 1 h in all or 30 min per step, unless `--build-timeout` or
`--build-step-timeout` says otherwise, each of which the run log's
`build:` line then has, e.g. ` build-timeout 2 h build-step-timeout 90 min`; `invalid_input` for a missing git reference or an
unreadable config); a fork PR not owned by the registry owner asks `[y/N]` when
the build starts (stdin and stderr terminals; on stderr with `--json`), before
any site is locked, or builds unasked with `--trust-fork` (needs `<PLUGIN>`;
`-y` never approves it); declined, no terminal or moved since the yes:
`not_approved`, nothing changed; a yes logs `build approved: commit <sha7>` before
that code runs (the log has `build started` first); a
system whose PHP may matter to the zip is [warned of](#the-systems-php) and logged
(`advice: …`);
`--repo <DIR> [--uncommitted]` (needs `<PLUGIN>`) builds from a local clone
as `apvm build --repo` does, never cached (`--no-cache` redundant): it is
opened before any site (relative to the CWD, its root used), so a path that
is no repository is `invalid_input` with nothing reached (`--dry-run`
included); shown as `Source   wp-rocket · HEAD (local: /src/wp-rocket[, +
uncommitted changes]; built after confirmation; not cached)`; an untrusted
clone asks as a fork PR does (`not_approved` when refused); `--uncommitted`
on a ref that is not `HEAD` is `invalid_input`; the run log's `build:` line
has ` local '<root>'[ +uncommitted]`;
`--from-repo <OWNER/REPO>` (needs `<PLUGIN>`, conflicts with `--repo`) builds
from another GitHub repository as `apvm build --from-repo` does, never cached:
a `release:` ref is `invalid_input` before any site (`--dry-run` included);
shown as `Source   wp-rocket · pr:3 (repo: <owner/repo>; built after
confirmation; not cached)`; another owner's repository asks as a fork PR does
(`not_approved` when refused); not found is `invalid_input`; the run log's
`build:` line has ` repo '<owner/repo>'`;
`--license <NAME>` (needs `<PLUGIN>`, only `wp-rocket`) puts a stored license
into the zip installed, as [`apvm build --license`](#license-in-the-zip) does
(read there when WP Rocket takes it over): looked up
before any site (`--dry-run` included), refusals are `invalid_input` and never
repeat a stored key, also one typed as a site, group or server id or in a `--zip`
path (without `--license`, see the limit there);
the `Source` line ends `; license <name>)`, the run log's `build:` line has
` license '<name>'`; a default license is never used: `warn  the default license is
not used for installs: …` (`--json`: in `warnings`), which `--no-license` silences;
a `--ver`
the build would refuse (other than letters, digits, `.`, `_`, `+`, `-`;
max 64; or with `+apvm-` in it, which is reserved) is `invalid_input` before any site;
a temp dir left by Ctrl-C (`apvm-deploy-*`, readable only by you; with
`--license` its zip holds the key) is removed by a later build once a day old,
on Windows only by you; during an upload or install the zip can stay on the
server too (`apvm.*` in the site's `--tmp-dir`, readable only by the plugin
files' owner), until an install there a day later, and the site's lock stays: make
sure that nothing of that run still works there, then `apvm site unlock <ID>` and run it again,
or wait 30 minutes (`apvm-ssh-*` folders, without secrets, stay in this machine's
temporary directory until you delete them). A
bare `N`/`#N` shows as `PR #N or branch N`. A run that fails before its
report ends its log with `failed: <code>: <message>` and prints `Log:
<path>`. If binding the built packages adds a confirmation reason (`network_restore`, `network_switch`), it asks again
(`confirmation_required` without a terminal, unless `-y`). Full
reference:
[`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-install--install-plugin-zips-and-apvm-builds).

`ownership` runs the same flow (nothing asks): every entry of the
plugin's folder must have the plugins directory's owner and group, with
its group bits (plan §6.8). Without `--fix` (or under the site policy
`check`) it reports; `--fix` repairs as the identity (`chgrp`, then
`chmod g+…`, each re-checked); `off`: `skipped` (`not checked: …`, no
lock, exit 0; gate on `wp status --ownership`, which exits 3). `-y` is
accepted and does nothing. apvm never runs anything as
root: a foreign owner is `ownership_unfixable` with lines under the row
(`found:`, `run as root:` one gated `chown` command, `precaution:` stop
PHP-FPM or the web server, cron/WP-Cron and FTP/SFTP sessions first). Full
reference:
[`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-ownership--owner-group-and-group-bits).

`run` runs one WP-CLI command per site under the site lock, as the site's
identity and WordPress user, its arguments quoted in a stdin script (no
shell reads them). WP-CLI globals other than `--url`, `--skip-plugins`,
`--skip-themes`, `--user`, `--format`, `--debug`, `--quiet` and
interactive or long-running commands are refused before connecting;
commands outside the read-only list (`eval` included) ask first (`-y`
without a terminal). One site: WP-CLI's raw stdout/stderr and its exit
status, 255 when apvm could not run it or did not see it end (a timeout or
lost connection: it may have run in part). Several: one escaped block per
site, exit 0 only if every site exited 0. Full reference:
[`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-run--any-wp-cli-command).

## Skill Command

APVM ships an [agent skill](https://agentskills.io/specification)
(`apvm-cli`) that teaches coding agents the full CLI surface. The skill files are
**embedded in the binary at compile time** ([`include_str!`](https://doc.rust-lang.org/std/macro.include_str.html)
in `src/commands/skill/embedded.rs`), so the command is fully self-contained:
no network access, works offline, and the installed skill always matches the
binary version exactly — both come from the same commit.

`--target` picks where it goes (default `all`; same bytes in each):

| `--target` | Project (default)            | Global (`-g`/`--global`)     | Read by |
|------------|------------------------------|------------------------------|---------|
| `claude`   | `./.claude/skills/apvm-cli/` | `~/.claude/skills/apvm-cli/` | Claude Code |
| `agents`   | `./.agents/skills/apvm-cli/` | `~/.agents/skills/apvm-cli/` | Codex, OpenCode, Gemini CLI, GitHub Copilot |
| `all`      | both                         | both                         | all of them |

```sh
# Install for the current project → ./.claude/… and ./.agents/skills/apvm-cli/
apvm skill install

# Install globally (all projects) → ~/.claude/… and ~/.agents/skills/apvm-cli/
apvm skill install -g
apvm skill install --global

# One target only
apvm skill install --target claude
apvm skill install -g --target agents

# Remove it again (same -g/--global and --target scoping)
apvm skill uninstall
apvm skill uninstall -g
apvm skill uninstall --target agents

# Also list the embedded files
apvm --verbose skill install
```

Behavior:

- Every selected target is tried, even after one fails, and reported on its
  own line (`Claude Code: …`, `other agents (.agents): …`); the command then
  exits 1 naming each failed target.
- Missing directories are created; an existing installation is **replaced**
  (stale files are removed). The write is staged, so a mid-write failure
  never leaves a half-written skill behind. A symlink at the destination
  (even dangling) is replaced by a real copy, never followed; a directory
  without a `SKILL.md` is **refused** (that target fails, nothing written
  there) — move or delete it manually.
- A project-local install outside a git repository prints a warning but still
  proceeds — the check is informational only.
- `apvm update` refreshes the installed global copies itself (see
  [Update Command](#update-command)); re-run `apvm skill install` inside a
  project to refresh its copy.
- GitHub Copilot reads `.claude/skills` and `.agents/skills` in a project and
  may list the skill twice (identical content); use `--target` to keep one.
  Codex lists it twice when installed both globally and in the project
  (`.agents`); OpenCode reads `~/.claude/skills` too but shows one entry.
- If `~/.agents/skills` is a symlink to `~/.claude/skills`, both targets are
  the same directory (`--target agents` also changes the Claude Code copy).
- `uninstall` removes **exactly** the `apvm-cli` skill directory of each
  target — never its parents (`.claude/`, `.agents/`, `skills/`) or sibling
  skills. It succeeds when the
  skill is not installed (idempotent), and refuses to remove a path that is a
  symlink, a plain file, or a directory without a `SKILL.md` (it points you
  to delete such content manually instead of guessing).

## Update Command

```sh
apvm update
```

Self-updates the `apvm` binary:

1. Fetches the [latest GitHub Release](https://docs.github.com/en/rest/releases/releases#get-the-latest-release) for this repository
2. Compares the release version against the current binary version using [semver](https://docs.rs/semver/1)
3. Downloads the platform-appropriate binary
4. Verifies its SHA-256 checksum against `checksums.txt`
5. Atomically replaces the running binary via [self-replace](https://docs.rs/self-replace/1)
6. Refreshes **exactly the installed global** skill targets
   (`~/.claude/skills/apvm-cli/`, `~/.agents/skills/apvm-cli/`) by running
   `skill install --global --target <all|claude|agents>` with the freshly
   installed binary (the running process still embeds the old skill files),
   then prints `<label>: refreshed <path>` per target (labels `Claude Code`,
   `other agents (.agents)`). It never creates a missing target; only a real
   directory holding `SKILL.md` counts as installed. Anything else there (a
   symlink, even dangling; a directory without `SKILL.md`; a file) is never
   written and gets a dim line: `<label>: <path> is not an apvm-installed
   skill (symlink|no SKILL.md|not a directory|cannot be inspected) — not
   refreshed`.
   When exactly one target is installed and the other's path is empty, a dim
   hint follows: `Other agents can use it too: apvm skill install -g --target
   <missing>`. Non-fatal: a failure warns and suggests the same command.

Project-local skill copies (`./.claude/skills/apvm-cli`,
`./.agents/skills/apvm-cli` in individual repositories) are not discoverable from here — re-run `apvm skill install`
inside a project to refresh its copy.

A successful run also records the checked version and timestamp in
`~/.apvm/update-check.json`, keeping the automatic notice below in sync.

### Automatic background update check

Every command **except** `update`, `uninstall` and a `--quiet`
`wp is-installed`/`wp is-active` (which prints nothing) runs the same latest-release
lookup **in the background**, without blocking, and — when a newer release is
found — prints a compact colored notice to stderr as the last output,
suggesting `apvm update`. It never self-updates and never changes the exit code
(only `apvm update` itself can fail).

The network lookup is **throttled to once per hour** via
`~/.apvm/update-check.json`; within that window the notice is served from the
cached result, so nearly every invocation does no network work. The check runs
concurrently with your command under a short timeout, so an unreachable GitHub
never stalls the CLI. It is skipped when stderr is not a TTY (pipes/CI) and can
be disabled with `APVM_NO_UPDATE_CHECK=1`.

**Supported platforms:**

| OS      | Architecture | Artifact name              |
|---------|--------------|----------------------------|
| macOS   | arm64        | `apvm-darwin-arm64`        |
| macOS   | x64          | `apvm-darwin-x64`          |
| Linux   | x64          | `apvm-linux-x64-gnu`       |
| Linux   | arm64        | `apvm-linux-arm64-gnu`     |
| Windows | x64          | `apvm-win32-x64-msvc.exe`  |

## Uninstall Command

```sh
# Interactive (prompts for confirmation)
apvm uninstall

# Skip confirmation
apvm uninstall -y
apvm uninstall --yes
```

Removes the `apvm` binary and its containing `bin/` directory, plus the
**global** skill copies (`~/.claude/skills/apvm-cli/`,
`~/.agents/skills/apvm-cli/`) when installed — a leftover skill would keep
steering agents toward a CLI that no longer exists. The plan lists one
`Skill  :` row per global copy found, labelled with its target (`Claude Code`,
`other agents (.agents)`). Skill removal is non-fatal: if it is refused
(symlink, stray file, no `SKILL.md`), the uninstall warns, still removes the
other copy and the binary, and exits 0. When `~/.agents/skills` is a symlink
to `~/.claude/skills`, both paths name one directory: the plan marks the
second `same directory as above` and it is removed once. Uses
[`self_replace::self_delete_outside_path`](https://docs.rs/self-replace/1/self_replace/fn.self_delete_outside_path.html) for cross-platform binary deletion:

- **Unix**: `unlink(2)` — the kernel keeps the inode alive until the process exits.
- **Windows**: Renames the `.exe` aside, spawns a helper process with `FILE_FLAG_DELETE_ON_CLOSE`.

Does **not** remove configuration files (`~/.apvm/config.json`), stored
licenses (`~/.apvm/licenses.json`) and which one is the default, the artifact
cache (`~/.apvm/cache/`), or **project-local** skills
(`./.claude/skills/apvm-cli`, `./.agents/skills/apvm-cli` in individual repositories) — remove those per
project with `apvm skill uninstall` (both targets by default) before
uninstalling the binary.

## GitHub Token Resolution

The CLI resolves a GitHub token from multiple sources, checked in order:

1. **Config file** — `apvm config set token ghp_xxx`
2. **`GITHUB_TOKEN`** environment variable
3. **`GH_TOKEN`** environment variable
4. **`gh auth token`** command ([gh CLI](https://cli.github.com/) ≥ 2.17.0)
5. **gh CLI config file** — `~/.config/gh/hosts.yml`

A token is **required** for private repositories (not for `--repo` builds; for `--from-repo`, when that repository is private). It is optional for public repositories (their PRs included) but recommended for higher API rate limits (5,000 vs 60 requests/hour).

## Default Paths

| Path                        | Purpose                                       |
|-----------------------------|-----------------------------------------------|
| `~/.apvm/`                  | APVM home directory                           |
| `~/.apvm/config.json`       | Configuration file                            |
| `~/.apvm/update-check.json` | Background update-notifier state (throttle)   |
| `~/.apvm/cache/`            | Default artifact cache store                  |
| `~/.apvm/inventory.json`    | Site inventory (`0600`; `APVM_INVENTORY` overrides) |
| `~/.apvm/licenses.json`     | WP Rocket licenses (`0600`; `APVM_LICENSES` overrides) |
| `~/.apvm/licenses.json.default` | The name of the default one (`0600`; follows `APVM_LICENSES`) |
| `~/.apvm/ssh-mux/`          | Shared SSH connections' sockets (`0700`)      |
| `~/.apvm/logs/sites/`       | Run logs of `apvm wp` commands (`0600`, newest 50 kept) |

These defaults are determined using the [`directories`](https://docs.rs/directories/6) crate for cross-platform home directory resolution.

## Debug Logging

```sh
RUST_LOG=debug apvm build backwpup 123 -v 5.1.0
RUST_LOG=trace apvm build backwpup 123 -v 5.1.0
```

Tracing is only initialized when the `RUST_LOG` environment variable is set. The CLI uses [`tracing-subscriber`](https://docs.rs/tracing-subscriber/0.3) with the [`EnvFilter`](https://docs.rs/tracing-subscriber/0.3/tracing_subscriber/filter/struct.EnvFilter.html) for filter syntax.

## Installation

### Quick Install (recommended)

**macOS / Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/wp-media/automation-plugin-version-manager/develop/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/wp-media/automation-plugin-version-manager/develop/install.ps1 | iex
```

Then set up [builds in a container](../../README.md#builds-on-windows), the recommended way on Windows.

### From Source

```sh
cargo install --path crates/cli
```

### Development Build

```sh
cargo build
# Binary at target/debug/apvm
```

## Dependencies

| Crate                                              | Version | Purpose                           |
|----------------------------------------------------|---------|-----------------------------------|
| [clap](https://docs.rs/clap/4)                    | 4       | CLI argument parsing (derive API) |
| [tokio](https://docs.rs/tokio/1)                  | 1       | Async runtime (`current_thread`)  |
| [indicatif](https://docs.rs/indicatif/0.18)       | 0.18    | Progress bars and spinners        |
| [console](https://docs.rs/console/0.16)           | 0.16    | Hidden input on Windows (license key) |
| [tracing](https://docs.rs/tracing/0.1)            | 0.1     | Structured logging                |
| [tracing-subscriber](https://docs.rs/tracing-subscriber/0.3) | 0.3 | Log formatting and filtering |
| [jiff](https://docs.rs/jiff/1)                    | 1       | Update-notifier timestamps        |
| [semver](https://docs.rs/semver/1)                | 1       | Version comparison for updates    |
| [self-replace](https://docs.rs/self-replace/1)    | 1       | Atomic binary self-replacement    |
| [sha2](https://docs.rs/sha2/0.11)                 | 0.11    | SHA-256 checksum verification     |
| [directories](https://docs.rs/directories/6)      | 6       | Platform home directory           |
| [tempfile](https://docs.rs/tempfile/3)             | 3       | Staging downloaded binaries       |
| [apvm-core](../core/README.md)                    | workspace | Core build and git logic        |
| [apvm-config](../config/)                          | workspace | Configuration types             |
| [apvm-sites](../sites/README.md)                   | workspace | Site inventory and plugin management over SSH |
| [apvm-storage](../storage/)                        | workspace | Artifact storage                |

## Running Tests

```sh
cargo test -p apvm
```

`cli_remote.rs` drives the site commands hermetically (fake `ssh`, `sudo`
and `wp`); the `*_e2e.rs` files run against the Docker sites harness and
are skipped unless `APVM_E2E_SITES=1` (see
[`tests/e2e/sites/README.md`](../../tests/e2e/sites/README.md)).
