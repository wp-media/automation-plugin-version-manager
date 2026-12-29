# APVM — Automation Plugin Version Manager

[![CI](https://github.com/wp-media/automation-plugin-version-manager/actions/workflows/ci.yml/badge.svg)](https://github.com/wp-media/automation-plugin-version-manager/actions/workflows/ci.yml)

A Rust CLI tool and library for building and managing multiple versions of WordPress plugins from any git reference (branch, tag, commit, PR, or GitHub Release), and for deploying them to WordPress sites over SSH.

Built for developers and QA engineers who need to quickly build plugins from specific PRs, put them on test sites, switch between versions, and automate version management.

# Available commands

| Command     | Description                                          |
|-------------|------------------------------------------------------|
| `build`     | Build a plugin from a git reference (PR, branch, tag, commit, release) |
| `list`      | List all available plugins                           |
| `info`      | Show detailed information about a plugin             |
| `cache`     | Inspect and maintain the artifact cache              |
| `config`    | View or change configuration settings                |
| `container` | Show or remove the images apvm makes for builds in a container |
| `license`   | Store WP Rocket licenses in a private file on this machine |
| `server`    | Manage the SSH servers of the site inventory, and test SSH to them |
| `site`      | Manage the WordPress sites on those servers, and probe them (read-only) |
| `group`     | Manage named groups of sites                         |
| `wp`        | Manage plugins on those sites: list, check, install (zips and builds), activate, deactivate, uninstall, reset, delete, ownership, any WP-CLI command |
| `skill`     | Install or remove the apvm agent skill (Claude Code and other agents) |
| `update`    | Update apvm to the latest version                    |
| `uninstall` | Uninstall apvm from this system                      |

Run `apvm --help` for full usage or `apvm <command> --help` for command-specific options.

For extended CLI documentation, see the [CLI crate README](crates/cli/README.md).

## Features

- **Build from any git ref** — branch, tag, commit SHA, or PR number
- **Local, fork and other-repository builds** — `--repo <DIR>` builds from a local clone (never cached), `--uncommitted` adds its working-tree changes on top of `HEAD`; `--from-repo <OWNER/REPO>` builds from another GitHub repository, e.g. a security advisory's private fork (never cached). Code that may not come from the plugin's repository owner (a fork PR, a clone of another origin, another owner's repository) asks `[y/N]` before anything is cloned or run; `--trust-fork` skips the question and is required without a terminal
- **Download from GitHub Releases** — skip the build entirely and download pre-built assets from a GitHub Release (e.g., `release:5.6.8`). Currently available for BackWPup
- **Special keyword refs** — use `tag:latest-stable`, `tag:latest`, `release:latest-stable`, `release:latest` (and their `previous-*` variants) to dynamically resolve the most recent tags or releases without knowing the exact version
- **Automatic ref detection** — `v1.0.0` resolves to a tag, `develop` to a branch, `123` to PR #123, and version-like inputs (e.g., `5.6.8`) are checked against GitHub Releases first (when the plugin supports releases)
- **Multi-variant builds** — e.g., BackWPup produces `free`, `pro-de`, and `pro-en` variants. You can choose which ones to build (`free` and `pro-en` are the defaults for BackWPup)
- **Persistent artifact cache** — builds and release downloads are cached (SQLite-indexed, on by default): rebuilding the same commit **at the same version** is served from the cache, and a partial request reuses cached variants and builds only the rest. Per-artifact provenance (`built`/`cache`/`downloaded`), a `--no-cache` override, a `--warm-cache` mode that primes the cache without producing output, and an `apvm cache` maintenance command
- **Version handling** — required or optional per plugin (BackWPup passes a version to its build and defaults to `9.99.99` when `--ver` is omitted; WP Rocket and Imagify auto-detect it from source, and when you pass `--ver` the requested version is rewritten into the plugin's source so the built artifact actually carries it)
- **Builds in a container** (the recommended way [on Windows](#builds-on-windows)) — `apvm build … --container` runs the plugin's npm/composer scripts in a throwaway Docker or Podman container, with the lowest PHP the plugin supports: no PHP, Composer or npm on your system. The scripts cannot read your files, keys or token, but they still reach the internet, your network and services on your machine, and what they put into the zip runs on your sites ([what it protects, and what not](crates/cli/README.md#in-a-container))
- **Site deployment** — keep servers, WordPress sites and groups in an inventory (`~/.apvm/inventory.json`), then install apvm builds or any plugin zip on one site or many over SSH, activate, deactivate, uninstall, reset or delete them, assert their state in scripts (`apvm wp is-active … --quiet`), and run any WP-CLI command. Plugin changes are planned (`--dry-run` shows the plan), verified by re-reading WordPress, and logged. Removing or replacing plugin files or data, or switching a sibling variant off, asks first (`-y` skips), as does a `wp run` that may write; WP-CLI runs as the plugins directory's owner and group, so files keep the site's ownership (see [Manage plugins on WordPress sites](#manage-plugins-on-wordpress-sites))
- **WP Rocket with its license** — `apvm license add reseller` keeps a license (email and key, under a name you choose) in a private file, `~/.apvm/licenses.json`; `apvm build wp-rocket pr:12 ./out --license reseller` puts it into the delivered zip, `wp-rocket-<version>-licensed-reseller.zip`. The key is asked for without showing it, never printed and never cached, but it is in that zip: do not share it. `apvm wp install … --license reseller` installs it on sites, and Node.js takes `license: 'reseller'`. `apvm license default reseller` lets a build typed at a terminal use it without `--license`; put `--no-license` into scripts ([details](crates/cli/README.md#license-in-the-zip))
- **Agent skill** — `apvm skill install` installs the bundled [agent skill](https://agentskills.io/specification) (`apvm-cli`) for Claude Code (`.claude/skills/`) and for Codex, OpenCode, Gemini CLI and GitHub Copilot (`.agents/skills/`), into the current project (`./`) or globally with `-g` (`~/`), so the agent knows the full CLI surface; `--target claude|agents` picks one. The skill is embedded in the binary — no network needed, always version-matched
- **Self-update** — `apvm update` downloads and replaces the binary with the latest release, verifying SHA-256 checksums (and refreshes exactly the installed global skill targets, never creating a missing one)
- **JSON output** — every command takes `--json`: one document on stdout, on success and on failure, with stable codes ([documents](.claude/skills/apvm-cli/references/json.md))
- **Automatic update notice** — every other command (except a `--quiet` `wp is-installed`/`is-active`) runs a non-blocking, background version check (throttled to once per hour) and, when a newer release exists, prints a concise notice suggesting `apvm update`. It never self-updates, never affects the exit code, and can be disabled with `APVM_NO_UPDATE_CHECK`
- **Self-uninstall** — `apvm uninstall` cleanly removes the binary and its directory (with `-y`/`--yes` to skip confirmation)
- **GitHub token auto-resolution** — automatically finds tokens from config, `GITHUB_TOKEN`, `GH_TOKEN`, `gh auth token`, or the gh CLI config file

## Supported Plugins

| Plugin    | Variants             | Version  | Releases | Repository |
|-----------|----------------------|----------|----------|------------|
| BackWPup  | free, pro-de, pro-en | Required | Yes      | Private    |
| WP Rocket | (single)             | Optional | No       | Public     |
| Imagify   | (single)             | Optional | No¹      | Public     |

¹ apvm does not download Imagify's GitHub Releases: only a few of them carry a
zip, as distribution goes to WordPress.org. Build a specific released version
from its tag instead, e.g. `apvm build imagify tag:v2.3.0`.

## Requirements

- [**Rust**](https://www.rust-lang.org/tools/install) ≥ 1.97.0 (2024 edition)
- **Git** installed and in `PATH` (≥ 2.31 for private repositories: apvm passes the token through `GIT_CONFIG_COUNT`)
- **GitHub authentication** for private repositories (optional for public). The tool auto-detects tokens from multiple sources (config file, environment variables, `gh` CLI)
- Plugin-specific build tools (npm, composer, gulp, rsync, zip, etc.) as needed (try `apvm info [plugin-name]` to learn more about a specific plugin). A build warns when the system's PHP is not the plugin's lowest one and that may matter to the zip ([details](crates/cli/README.md#the-systems-php)). With [`--container`](crates/cli/README.md#in-a-container) Docker or Podman (4.0 or later) replaces them all: the recommended way [on Windows](#builds-on-windows), with Docker Desktop set to Linux containers, its default
- For site deployment: the OpenSSH client, and on each server key-based SSH, POSIX `sh`, WP-CLI and, when the plugin files belong to another user, password-less `sudo` ([details](.claude/skills/apvm-cli/references/sites.md#requirements))

## Installation

### Quick Install (recommended)

Install the latest pre-built binary with a single command — no Rust toolchain required.

If the tool was already installed, executing this again will attempt to update to latest stable version available.

**macOS / Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/wp-media/automation-plugin-version-manager/develop/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/wp-media/automation-plugin-version-manager/develop/install.ps1 | iex
```

Then set up [builds in a container](#builds-on-windows), the recommended way on Windows.

The installer will:
- Detect your OS and architecture
- Download the correct binary from the [latest GitHub release](https://github.com/wp-media/automation-plugin-version-manager/releases/latest)
- Verify its SHA-256 checksum
- Install it to `~/.apvm/bin/` and add it to your `PATH`

To override the install directory, set `APVM_INSTALL` before running:

```sh
APVM_INSTALL=/opt/apvm curl -fsSL https://raw.githubusercontent.com/wp-media/automation-plugin-version-manager/develop/install.sh | sh
```

### Builds on Windows

**On Windows, build in a container (recommended).** Install [Docker Desktop](https://docs.docker.com/desktop/setup/install/windows-install/), start it, and run this once:

```powershell
apvm config set container true
```

The commands of every build then run in a Linux container, the same way as in a container on macOS or Linux. Builds directly on Windows are little tested in real use, WP Rocket is packaged in another way there, and Imagify can't be built there at all.

- It is a recommendation: `--no-container` builds on Windows itself, as does every build without this setting or `--container`.
- Node.js does not read this setting: pass `container: true` [there](crates/napi/README.md#builds-in-a-container).
- Everything else (downloads of releases, sites, licenses, the cache) runs on Windows directly, with or without a container.

[What a container protects, needs and costs](crates/cli/README.md#in-a-container)

### Install from Source

If you have the Rust toolchain installed, you can build and install from source via [`cargo install`](https://doc.rust-lang.org/cargo/commands/cargo-install.html):

```sh
cargo install --path crates/cli
```

This compiles in release mode and places the `apvm` binary in `~/.cargo/bin/`, which should already be in your `PATH`.

#### Updating to new version (Easy way)

Just execute the same script for quick installation.

#### Updating from source (after code changes)

After pulling changes or switching branches, reinstall with `--force` to overwrite the existing binary:

```sh
cargo install --path crates/cli --force
```

The [`--force`](https://doc.rust-lang.org/cargo/commands/cargo-install.html#install-options) flag is required when reinstalling a package at the same version number.

### Development Build

For local development (unoptimized, faster compile):

```sh
cargo build
```

Binary at `target/debug/apvm`.

## Node.js / N-API Bindings (`apvm-napi`)

This repository includes a Node.js package powered by [`napi-rs`](https://napi.rs/), exposed as `apvm-napi`.

```ts
import { Apvm } from 'apvm-napi';

const apvm = await Apvm.create();
const output = await apvm.buildFromBranch('wp-rocket', 'develop', '/tmp/apvm-output');
console.log(output.result.artifacts.map((a) => a.filename));
```

The cache is maintainable from Node too, at parity with `apvm cache`:

```ts
const cache = apvm.cache(); // or ApvmCache.open({ cacheDir }) — no GitHub client needed
await cache.clean({ olderThan: '30d' });
const issues = await cache.verify(); // [] = healthy; rejections carry err.code ('CacheCorrupted' → cache.repair())
```

So are the images of container builds, at parity with `apvm container`: `await apvm.containerStatus()`, `await apvm.cleanContainers({ dryRun: true })`.

Sites are managed from Node too: `SiteInventory` edits the same inventory file as the CLI, and `apvm.sites()` returns a `SiteManager` that probes, lists, checks and changes plugins on them (see [Site Inventory](crates/napi/README.md#site-inventory) and [Site Manager](crates/napi/README.md#site-manager)).

For extended documentation about the Node.js bindings, see the [NAPI crate README](crates/napi/README.md).

## CLI Usage

### Build a Plugin

```sh
# Build from a branch
apvm build backwpup develop -v 5.1.0

# Build from a tag
apvm build backwpup v5.1.0 -v 5.1.0

# Build from a PR number
apvm build backwpup 123 -v 5.1.0

# Build from a commit SHA
apvm build backwpup abc1234 -v 5.1.0

# Explicit ref prefixes
apvm build backwpup tag:v5.1.0 -v 5.1.0
apvm build backwpup branch:develop -v 5.1.0
apvm build backwpup commit:abc1234 -v 5.1.0
apvm build backwpup pr:123 -v 5.1.0

# Download pre-built assets from a GitHub Release (no build required)
apvm build backwpup release:5.6.8

# Special keyword refs — latest/previous tags and releases
apvm build backwpup tag:latest-stable -v 5.1.0
apvm build backwpup tag:latest -v 5.1.0
apvm build backwpup release:latest-stable
apvm build backwpup release:latest

# Build specific variants only
apvm build backwpup 123 -v 5.1.0 --variants free,pro-en

# Specify output directory (default: current directory)
apvm build backwpup 123 -v 5.1.0 ./dist

# Verbose output (shows commands and full output)
apvm --verbose build backwpup 123 -v 5.1.0

# Build from a local clone (never cached); --uncommitted adds working-tree changes on top of HEAD
apvm build wp-rocket HEAD ./out --repo ~/src/wp-rocket
apvm build backwpup HEAD --repo . --uncommitted

# Run the build commands in a container (Docker or Podman): needs no PHP, Composer or npm here
apvm build wp-rocket pr:12 ./out --container

# A fork PR of another owner asks [y/N] first: building runs its npm/composer scripts with your permissions
# (with --container: away from your files, keys and token, not from your network).
# --trust-fork builds without asking (required without a terminal: scripts, CI)
apvm build imagify pr:123 --trust-fork

# Build from another GitHub repository (e.g. an advisory's private fork; never cached)
apvm build wp-rocket pr:3 ./out --from-repo <owner>/<repo>

# WP Rocket with a stored license in the zip (the zip then holds the key: do not share it)
apvm license add reseller --email qa@example.test
apvm build wp-rocket pr:12 ./out --license reseller

# From now on without --license, on a terminal only; --no-license leaves it out (put that into scripts)
apvm license default reseller
```

`--repo` resolves `<GIT_REF>` in the clone (`HEAD`, a branch, a tag, a SHA, `origin/x`; not `pr:`/`release:`) and only reads it. A clone with no `origin` or another one, or whose built commit is the tip of a branch tracking a PR ref or another repository, asks first, like a fork PR. Builds of other owners' forks are never stored in the cache. Details: [Local repository builds](crates/cli/README.md#local-repository-builds). `--from-repo` resolves `<GIT_REF>` in that repository (not `release:`); one of the registry owner (`wp-media`, e.g. an advisory fork) is trusted, another owner's asks first; a private one needs a token that can read it. Details: [Other GitHub repositories](crates/cli/README.md#other-github-repositories). Other remotes and fork PRs for `apvm wp install`: [Building from other sources](.claude/skills/apvm-cli/references/git-refs.md#building-from-other-sources).

For WP Rocket and Imagify the version lives in the plugin's source, so `-v` is
optional: omit it and the version is auto-detected (the artifact is named
automatically, e.g. `imagify-<version>.zip`). Pass `-v` to **override** it — the
requested version is rewritten into the plugin's main PHP file (both the
`Version:` header and the runtime version constant) before packaging, so the
built artifact actually carries it:

```sh
# Imagify — public repo, version in source, single artifact
apvm build imagify develop            # build from develop, version auto-detected
apvm build imagify tag:v2.3.0         # build a specific released version from its tag
apvm build imagify pr:123             # build from a pull request
apvm build imagify develop ./dist     # choose an output directory
apvm build imagify develop -v 2.9.9   # override: artifact + source report 2.9.9
```

When a version is auto-detected (no `-v`), or when a cached build of the same
commit is reused, no rewrite happens. A cache hit requires the commit **and**
the version to match: a cached build of the same commit at a *different* version
is never served in its place — apvm rebuilds at the requested version instead.

**Ref auto-detection rules:**

| Input       | Resolved as             |
|-------------|-------------------------|
| `develop`   | Branch                  |
| `v1.0.0`    | Tag (if exists), else branch  |
| `abc1234`   | Commit SHA (7–40 hex)   |
| `123`       | PR #123                 |
| `#123`      | PR #123 (`#` stripped)  |
| `5.6.8`     | GitHub Release (if the plugin has releases), else tag/branch |
| `release:5.6.8` | GitHub Release (explicit) |

**Special keyword refs:**

| Keyword                  | Resolves to                                              |
|--------------------------|----------------------------------------------------------|
| `tag:latest-stable`      | Latest tag excluding `-alpha`, `-beta`, `-rc` suffixes   |
| `tag:previous-stable`    | Previous stable tag                                      |
| `tag:latest`             | Very latest tag (including prereleases)                   |
| `tag:previous-latest`    | Tag right before the latest                              |
| `release:latest-stable`  | Latest stable GitHub Release (non-prerelease, non-draft) |
| `release:previous-stable`| Previous stable release                                  |
| `release:latest`         | Very latest non-draft release (including prereleases)     |
| `release:previous-latest`| Previous non-draft release                               |

Tags are sorted by creation date (most recent first). Releases are fetched from the [GitHub Releases API](https://docs.github.com/en/rest/releases/releases). Drafts are always excluded from release keywords.

### Warm the Cache

`--warm-cache` runs the **same pipeline** as a build — resolve the ref, reuse whatever is already cached, and build or download only what is missing — then stores everything into the cache (when it is on and usable). The one difference is that it produces **no output**: nothing is written to an output directory. Use it to prime the cache so a later build of the same reference is an instant hit.

```sh
# Prime the cache for a branch (no output directory is written)
apvm build backwpup develop -v 5.1.0 --warm-cache

# Warm specific variants
apvm build backwpup 123 -v 5.1.0 --variants free,pro-en --warm-cache

# Warm a release's pre-built assets into the cache
apvm build backwpup release:5.6.8 --warm-cache
```

The summary distinguishes what was already cached (`reused`) from what had to be `built` or `downloaded` to warm it — all of which are cached afterwards. With the cache off or unusable the warm still runs and succeeds, but stores nothing: a warning says why, and the summary reads `Cache not warmed` and `not cached`. It reads `Cache partly warmed` when only some files are in the cache (e.g. another process removed the rest meanwhile); the others are marked `(not cached)`. `--warm-cache` cannot be combined with `--no-cache` (warming _is_ a cache operation — this is a hard error). An output directory is a no-op with `--warm-cache` rather than an error: passing one is accepted and simply ignored, with a note printed to explain why. `--warm-cache` is refused with `--repo`, `--from-repo` and for a fork PR of another owner: none is ever cached.

### List Plugins

```sh
apvm list
```

### Plugin Details

```sh
apvm info backwpup
apvm info wp-rocket
```

Shows repository, the WordPress plugin slug(s) its builds install to, version
requirement, available variants (with their slug, and the marker that tells
same-slug variants apart), plugin family traits, and required build tools.

### Configuration

```sh
# Show all settings
apvm config

# Get a specific value
apvm config get token

# Set GitHub token (required for private repos)
apvm config set token ghp_xxxxxxxxxxxx

# Set custom cache directory
apvm config set cache-dir /path/to/cache

# Toggle the artifact cache (default: true)
apvm config set cache false

# Run every build's commands in a container (`apvm build`, `apvm wp install`), with this engine (default: false; Docker, else Podman)
apvm config set container true
apvm config set container-engine podman

# Remove a value (revert to default)
apvm config unset token

# Show config file path
apvm config path
```

### Environment Variables

- **`APVM_CACHE_DIR`** — Overrides the artifact cache directory for this run.
  Highest precedence: wins over the config file's `cache-dir` and the default
  `~/.apvm/cache`. Honored by both the build commands and `apvm cache`.
- **`GITHUB_TOKEN`** / **`GH_TOKEN`** — GitHub token used when none is set in
  config (part of token auto-resolution).
- **`APVM_INVENTORY`** — Uses another site inventory file instead of
  `~/.apvm/inventory.json` for this run (an empty value means the default).
- **`APVM_LICENSES`** — Uses another license file instead of
  `~/.apvm/licenses.json` for this run (an empty value means the default).
- **`NO_COLOR`** — Set to any non-empty value to disable colored output.
- **`RUST_LOG`** — Enables logging output (`debug`, `trace`, …), written to stderr.
- **`APVM_NO_UPDATE_CHECK`** — Set to any non-empty value to disable the
  automatic background update check and its notice (see
  [Automatic update notice](#automatic-update-notice)).

`APVM_CACHE_DIR` is handy for pointing a run at a throwaway cache so it doesn't
read from or warm your real `~/.apvm/cache` — for example in CI or when testing:

```sh
# Build against an ephemeral cache; your real cache is left untouched
APVM_CACHE_DIR="$(mktemp -d)" apvm build imagify develop ./out
```

It is honored by both the build commands and `apvm cache` (so maintenance
targets the same directory the build used).

### Manage plugins on WordPress sites

```sh
# Inventory: SSH defaults, a server (tested on add), sites (probed on add), a group
apvm server defaults --user deploy --key ~/.ssh/id_ed25519
apvm server add eu-1 --host 203.0.113.10   # a host ssh has never seen fails (ssh_host_key_unknown): check its fingerprint, pass --trust-new-host-key
apvm site add shop --server eu-1 --path /var/www/shop --url https://shop.example.com
apvm site add blog --server eu-1 --path /var/www/blog --url https://blog.example.com
apvm group add qa shop blog
apvm site test -g qa                    # read-only probe: who WP-CLI runs as, WordPress, the WordPress user

# Read and assert
apvm wp list -g qa
apvm wp is-active -s shop backwpup-pro --quiet && echo active   # exit 0 yes, 1 no, 2 refused, 3 cannot tell

# Change (plan → confirm if risky → apply → verify → report; --dry-run, -y, --json)
apvm wp install -g qa backwpup pr:123 --variants pro-en --activate   # built once the plan is confirmed (or needs none) and a site acts; never with --dry-run
apvm wp install -s shop wp-rocket pr:12 --container                  # its build commands run in a container
apvm wp install -s shop --zip ./akismet.zip --force
apvm wp deactivate -g qa backwpup-pro
apvm wp uninstall -s blog backwpup-pro -y
apvm wp ownership -g qa --project backwpup --fix
apvm wp run -g qa -- cache flush        # any WP-CLI command; asks when it may write
```

- **Safe by design:** each step is its own WP-CLI process, verified by re-reading WordPress; removals deactivate first, in a separate process, so the plugin's uninstall routine runs; activations end with a check that WordPress still boots; one lock per site; unreachable sites are reported, never counted as "not installed".
- **Ownership:** WP-CLI runs as the plugins directory's owner and group (`sudo -n -u <owner> -g <group>`, e.g. `ftpuser:www-data` on FTP-owned sites), and group bits are repaired without root. apvm never changes anything as root, unless a site opts in with `--allow-root` (see [setup](.claude/skills/apvm-cli/references/sites.md#who-wp-cli-runs-as-the-identity)).
- **Variants:** BackWPup free and pro are independent plugins; activating one next to the other switches it off unless `--keep-siblings`; `pro-de`/`pro-en` are told apart on the site.
- Every run writes a log to `~/.apvm/logs/sites/`. After file changes, a note reminds you to reload PHP-FPM if its OPcache does not check timestamps (apvm never resets caches).

Setup (server requirements, sudoers recipes, the WordPress user, multisite) and the full command reference: [`references/sites.md`](.claude/skills/apvm-cli/references/sites.md); summary per command: [CLI crate README](crates/cli/README.md#server-command).

### Cache Maintenance

```sh
# Usage totals and per-project breakdown
apvm cache info

# Remove cached entries (preview with --dry-run; scope by kind/project/age)
apvm cache clean --dry-run
apvm cache clean --older-than 30d --project backwpup

# Verify integrity, remove what verify found, or recover a corrupt database
apvm cache verify --checksum
apvm cache gc --checksum
apvm cache repair

# Remove everything
apvm cache clear -y
```

See the [CLI crate README](crates/cli/README.md#cache-command) for the full
cache command reference.

### Install the Agent Skill

```sh
# Into the current project (./.claude/skills/apvm-cli/ and ./.agents/skills/apvm-cli/)
apvm skill install

# Globally, for all projects (~/.claude/skills/apvm-cli/ and ~/.agents/skills/apvm-cli/)
apvm skill install -g

# One target only: claude (Claude Code) or agents (Codex, OpenCode, Gemini CLI, GitHub Copilot)
apvm skill install --target agents

# Remove it again (same -g/--global and --target scoping; only the apvm-cli skill is removed)
apvm skill uninstall
apvm skill uninstall -g
```

Installs the bundled `apvm-cli` [agent skill](https://agentskills.io/specification) so your coding agent knows the full CLI surface: `.claude/skills/` for Claude Code, `.agents/skills/` for Codex, OpenCode, Gemini CLI and GitHub Copilot (default `--target all`: both, same content; Copilot reads both in a project and may list it twice — `--target` keeps one; Codex lists it twice when installed both globally and in the project — uninstall one scope). The skill files are embedded in the binary at compile time, so the command works offline and the installed skill always matches the binary version. Every target is tried; the command fails naming any target that failed. Existing installations are replaced (a directory without `SKILL.md` is refused, never deleted); `uninstall` removes only the `apvm-cli` skill directory, never `.claude/`, `.agents/` or other skills. See the [CLI crate README](crates/cli/README.md#skill-command) for details.

### Update

```sh
apvm update
```

Downloads the latest release from GitHub, verifies the SHA-256 checksum, and atomically replaces the running binary. Each installed global skill target (`~/.claude/skills/apvm-cli/`, `~/.agents/skills/apvm-cli/`; a real directory with `SKILL.md`) is refreshed to match the new version; a missing one is never created. Anything else at a target's path (a symlink, a directory without `SKILL.md`, a file) is never written, only reported as `<label>: <path> is not an apvm-installed skill (<reason>) — not refreshed`. When only one is installed and nothing occupies the other's path, a hint shows `apvm skill install -g --target <missing>` (project-local copies: re-run `apvm skill install` per project). Supports macOS (arm64/x64), Linux (x64/arm64), and Windows (x64).

### Automatic update notice

Every command other than `update`, `uninstall` and a `--quiet` `wp is-installed`/`wp is-active` (which prints nothing) performs a **non-blocking, background** check for a newer release and — when one exists — prints a concise, colored notice to stderr as the last thing on screen, suggesting `apvm update`. Key properties:

- **Throttled** — the network check runs at most **once per hour**, tracked in `~/.apvm/update-check.json`. Repeated invocations within the hour reuse the cached result, so nearly every run does no network work and stays instant.
- **Report-only** — it never downloads or replaces anything; upgrading is always an explicit `apvm update`.
- **Safe** — the check runs concurrently with your command and is bounded by a short timeout, so a slow or unreachable GitHub never stalls the CLI, and it **never changes the exit code** (only `apvm update` itself can fail).
- **Quiet by default where it should be** — suppressed when stderr is not a TTY (pipes, CI), rendered without color when `NO_COLOR` is set (to any non-empty value), and disabled entirely by `APVM_NO_UPDATE_CHECK=1`.

Running `apvm update` also refreshes this state, so the notice stays in sync and does not immediately re-report.

### Uninstall

```sh
# Interactive (asks for confirmation)
apvm uninstall

# Skip confirmation
apvm uninstall -y
```

Removes the `apvm` binary and its `bin/` directory, plus the global skill copies (`~/.claude/skills/apvm-cli/`, `~/.agents/skills/apvm-cli/`) if installed; the plan lists each one found. A skill copy it refuses to delete (e.g. a symlink) only warns: the rest is still removed. Does not remove configuration, stored licenses, build artifacts, or project-local skills (`./.claude/skills/apvm-cli`, `./.agents/skills/apvm-cli`; run `apvm skill uninstall` inside each project first, which removes both).

### GitHub Token Resolution

The CLI and NAPI bindings resolve a GitHub token from multiple sources, checked in order:

1. **Config file** — `apvm config set token ghp_xxx`
2. **`GITHUB_TOKEN`** environment variable
3. **`GH_TOKEN`** environment variable
4. **`gh auth token`** command ([gh CLI](https://cli.github.com/) ≥ 2.17.0)
5. **gh CLI config file** — `~/.config/gh/hosts.yml`

A token is **required** for private repositories (e.g., BackWPup, or a private `--from-repo` repository), except for `--repo` builds, which use one only for the private libraries of BackWPup [in a container](crates/cli/README.md#in-a-container). It is optional for public repositories (their PRs included) but recommended for higher API rate limits (5,000 vs 60 requests/hour).

### Debug Logging

```sh
RUST_LOG=debug apvm build backwpup 123 -v 5.1.0
RUST_LOG=trace apvm build backwpup 123 -v 5.1.0
```

Tracing is only enabled when `RUST_LOG` is set. See the [`tracing-subscriber` EnvFilter docs](https://docs.rs/tracing-subscriber/0.3/tracing_subscriber/filter/struct.EnvFilter.html) for filter syntax.

## Project Structure

```
crates/
├── cli/        CLI binary (clap-based), owns defaults and user interaction
├── config/     Pure configuration types (no I/O, no defaults)
├── container/  Docker and Podman for container builds (`--container` of `apvm build` and `apvm wp install`; `apvm container` shows and removes its images)
├── core/       Core library: building, git, GitHub API, version detection
├── napi/       Node.js N-API bindings (napi-rs cdylib)
├── process/    Child processes that never outlive their work (shared)
├── sites/      Site inventory and plugin management over SSH
└── storage/    SQLite-backed artifact cache (builds + release assets)
```

### Architecture

- **Config** — pure `serde` types for configuration. No file I/O, no hardcoded paths.
- **Core** — orchestrates builds (resolve ref → cache fast path → clone → checkout → detect version → build → collect artifacts), downloads from GitHub Releases, integrates the artifact cache (serve on hit, reuse partial variants, warm after builds), implements the cache-maintenance actions behind `apvm cache` (one implementation, built to be shared by every front end), git operations, and GitHub API via [octocrab](https://docs.rs/octocrab/0.55). For extended documentation, see the [Core crate README](crates/core/README.md).
- **Storage** — the SQLite-backed artifact cache: one embedded database indexes builds (keyed by project/version/commit, per-variant artifacts) and release assets (keyed by tag/filename), with health-checked lookups, LRU-style aging, and maintenance operations (clean, gc, verify, repair) that never touch files the store did not create. For extended documentation, see the [Storage crate README](crates/storage/README.md).
- **Process** — the one way apvm starts child processes (git, build steps, `ssh`): a cancelled call kills the child and every process it started, and a `ProcessScope` lets the Node bindings kill a whole environment's processes at exit. For extended documentation, see the [Process crate README](crates/process/README.md).
- **Sites** — the site inventory (servers, sites, groups) and everything that runs on WordPress sites over the system OpenSSH client: the read-only probe that picks who WP-CLI runs as, typed WP-CLI commands and strict parsers, the planner and verified executor, uploads, ownership checks, the site lock, `wp run`, and run logs. Core uses it to install its builds. For extended documentation, see the [Sites crate README](crates/sites/README.md).
- **Container** — builds in a container, without knowing plugins: finds Docker or Podman, makes the images from pinned ones and removes old ones, and runs the container that keeps the scripts away from the system and ends with apvm. For extended documentation, see [In a container](crates/cli/README.md#in-a-container) and the crate's rustdoc.
- **NAPI** — Node.js bindings via [napi-rs](https://napi.rs/). Exposes the core library as a native addon with async support on the tokio runtime. For extended documentation, see the [NAPI crate README](crates/napi/README.md).
- **CLI** — owns default paths (`~/.apvm`, `~/.apvm/cache`), provides progress display via [indicatif](https://docs.rs/indicatif/0.18), and delegates all logic to core. For extended documentation, see the [CLI crate README](crates/cli/README.md).

## Running Tests

```sh
# All tests
cargo test

# Specific crate
cargo test -p apvm-core
cargo test -p apvm-storage
cargo test -p apvm-process
cargo test -p apvm-sites
cargo test -p apvm-config
cargo test -p apvm-container
cargo test -p apvm

# Node.js tests (Vitest)
npm test
```

### Local setup and pitfalls

Beyond [Requirements](#requirements) and the [addon build prerequisites](crates/napi/README.md#requirements), a full local run needs:

- **Native build:** `build-essential pkg-config libssl-dev`, plus `perl` and `make`: `--all-features` (as in the validation suite's clippy) turns on `vendored-openssl`, which compiles OpenSSL.
- **Plugin builds** (live build tests; `gulp-cli` only for BackWPup builds): `composer` (`COMPOSER_MEMORY_LIMIT=-1` if it runs out of memory), `npm install --global gulp-cli`, `bash curl rsync zip unzip`, and PHP with `zip curl mbstring xml openssl`.
- **E2E sites harness:** Docker Engine with the compose plugin, `shellcheck` (CI lints every harness script); details in [tests/e2e/sites](tests/e2e/sites/README.md). `sqlite3` helps to inspect a cache's `apvm.db`.

Tests that build live from GitHub (napi [`__tests__/apvm.test.ts`](__tests__/apvm.test.ts): the wp-rocket and imagify builds and the wp-rocket `warmCache`; Rust `imagify_build_e2e`, `#[ignore]`d, run with `--ignored`):

- A "Couldn't connect to server" is usually a network drop: probe (`curl --connect-timeout 6` to github.com and another host) and re-run before debugging.
- Imagify's build resolves `roave/security-advisories` `dev-master`, which conflicts with unpatched PHP releases (at writing: needs ≥ 8.2.36, 8.3.37, 8.4.28 or 8.5.13; the bound moves with new advisories). The napi test takes ≈ 480 s of its 600 s limit, so it can time out under load: re-run it alone; never skip or loosen it.

## Key Dependencies

| Crate                | Version | Purpose                        |
|----------------------|---------|--------------------------------|
| [clap](https://docs.rs/clap/4)             | 4       | CLI argument parsing           |
| [tokio](https://docs.rs/tokio/1)           | 1       | Async runtime                  |
| [octocrab](https://docs.rs/octocrab/0.55)  | 0.55    | GitHub API client              |
| [reqwest](https://docs.rs/reqwest/0.13)    | 0.13    | HTTP client (release asset downloads) |
| [serde](https://docs.rs/serde/1)           | 1       | Serialization/deserialization  |
| [napi](https://docs.rs/napi/3)             | 3       | Node.js N-API bindings         |
| [indicatif](https://docs.rs/indicatif/0.18)| 0.18    | Progress bars and spinners     |
| [console](https://docs.rs/console/0.16)    | 0.16    | Hidden input (license key)     |
| [thiserror](https://docs.rs/thiserror/2)   | 2       | Error type derivation          |
| [tracing](https://docs.rs/tracing/0.1)     | 0.1     | Structured logging             |
| [jiff](https://docs.rs/jiff/1)             | 1       | Timestamps                     |
| [sha2](https://docs.rs/sha2/0.11)          | 0.11    | Artifact hashing               |
| [zip](https://docs.rs/zip/9)               | 9       | ZIP archive creation           |
| [which](https://docs.rs/which/8)           | 8       | Tool dependency checking       |
| [walkdir](https://docs.rs/walkdir/2)       | 2       | Recursive directory traversal  |
| [self-replace](https://docs.rs/self-replace/1) | 1   | Atomic binary self-replacement |
| [semver](https://docs.rs/semver/1)         | 1       | Semantic version parsing       |

## CI

The project uses GitHub Actions for continuous integration ([ci.yml](.github/workflows/ci.yml)).

| Job | Description |
|-----|-------------|
| **Check** | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo doc -D warnings` |
| **Build NAPI** | Builds native `.node` binaries for 5 targets (macOS ARM64/x64, Linux x64/ARM64, Windows x64) |
| **Test** | Runs `cargo test --workspace` + `npm test` on Linux x64, macOS ARM64 and Windows x64, plus `npm run typecheck` on Linux |
| **E2E sites harness** | Lints the harness scripts (shellcheck), starts the Docker sites harness ([tests/e2e/sites](tests/e2e/sites/README.md): sshd, sudo, WordPress single site, multisite and an FTP-owned site) and runs the SSH, probe, staging, ownership, lock, install, multisite and `wp run` E2E tests of `apvm-sites` and the CLI |
| **E2E QA mirror** | Builds a Docker copy of the shared QA site and checks it against its recorded facts and `apvm site test` |
| **Container** | Runs the tests of [`apvm-container`](crates/container) with the runner's Docker and rootless Podman ([tests/e2e/container](tests/e2e/container)) |
| **Container builds** | Builds WP Rocket and Imagify in both engines, compares WP Rocket with a build on the runner, tries a hostile plugin and a killed build |
| **Commit Artifacts** | Auto-commits updated `.node` binaries, `index.js` and `index.d.ts` on push to `develop` |
| **CI (gate)** | Single required status check for branch protection |

[qa-pins.yml](.github/workflows/qa-pins.yml) runs daily (and on demand): it compares the QA mirror's pinned downloads with upstream and fails while one differs ([details](tests/e2e/sites/qa/README.md#pins)).

[container-pins.yml](.github/workflows/container-pins.yml) runs weekly (and on demand) what is too slow for every push about builds in a container: the cost of each image on x64 and ARM64 against what apvm tells, many builds in a row, macOS (Intel) and Windows. A pinned download (Alpine, PHP, Composer) that is behind is no failure: the run shows a notice.

In both, a job that fails gets one second try, and the run is red only if that fails too. GitHub then mails who last changed the schedule (or enabled the workflow again); neither opens an issue. A run can also end cancelled (a job at its time limit, or somebody); with GitHub's mails set to failed runs only nobody would hear of it, so [cancelled-is-failed.yml](.github/workflows/cancelled-is-failed.yml) fails for it. GitHub switches schedules off after 60 days without activity in the repository.

## Releasing

Releases are cut by pushing a SemVer tag `vX.Y.Z` (e.g. `v3.3.0`), which runs [release-cli.yml](.github/workflows/release-cli.yml): it builds the CLI for all 5 platforms and publishes a GitHub Release with the binaries and `checksums.txt`.

1. If a pin of the container images is behind (notice of the last `Container pins` run, or `APVM_E2E_CONTAINER=docker RUNNER_TEMP="$(mktemp -d)" tests/e2e/container/pins.sh newer`, which needs `skopeo`), bump it: PHP in `crates/container/src/php.rs`, Alpine in `crates/container/src/image/recipe.rs`, Composer and its checksum in `crates/container/src/image/recipe/base.sh`; users' images are then made anew. After the merge run the workflow `Container pins` by hand on `develop`.
2. Compare the skill (`.claude/skills/apvm-cli`) with the binary.
3. Bump the workspace `version` in `Cargo.toml`, `package.json` / `package-lock.json`, and the version line in `.claude/skills/apvm-cli/SKILL.md`; merge to `develop`.
4. Wait for CI on `develop` to pass and push its `chore: update NAPI binaries` commit.
5. Tag **that** commit, so the tag also carries the matching `.node` binaries for packages installed from git:

   ```sh
   git tag -a v3.3.0 -m "apvm v3.3.0"
   git push origin v3.3.0
   ```

The workflow rejects a tag that is not `v` + strict [SemVer](https://semver.org/) or that does not match `Cargo.toml`. A pre-release tag (`v3.4.0-rc.1`) is published as a GitHub pre-release and never marked latest, so `apvm update` and the install scripts ignore it. Releases up to 3.2.0 were tagged `cli/vX.Y.Z`; those tags are kept as history only.

The Node package can be installed straight from a tag, either exactly (`github:wp-media/automation-plugin-version-manager#v3.3.0`) or by range (`github:wp-media/automation-plugin-version-manager#semver:^3.3.0`, see [npm Git URLs](https://docs.npmjs.com/cli/configuring-npm/package-json#git-urls-as-dependencies)).

## License

MIT — see [package.json](package.json) and crate manifests.
