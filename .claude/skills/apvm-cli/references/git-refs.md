# Git reference formats for `apvm build`

The `<GIT_REF>` argument accepts many formats. APVM **auto-detects** the type
or accepts an **explicit prefix** for disambiguation. This file mirrors the
`apvm build --help` long-help text (`crates/cli/src/commands/build.rs`,
`after_long_help`).

## Automatic detection (no prefix)

| Input     | Resolved as                                                |
|-----------|------------------------------------------------------------|
| `123`     | PR #123 (or branch if PR doesn't exist)                    |
| `#123`    | PR #123 (`#` stripped by the CLI)                          |
| `develop` | Branch name                                                |
| `v1.0.0`  | Tag (if exists) or branch                                  |
| `abc1234` | Commit SHA (7–40 hex characters)                           |
| `5.6.8`   | Version → tries GitHub Release first, then tag/branch     |

The CLI normalizes `#123` → `123` before resolution (`#` is only stripped
when followed by digits, e.g. `#abc` is **not** treated as a PR).

## Explicit prefixes

Use these when the auto-detected type isn't what you want (e.g., you have a
branch named `v1.0.0` and want the tag instead).

| Prefix      | Example              | Description                        |
|-------------|----------------------|------------------------------------|
| `pr:`       | `pr:123`             | Force PR interpretation (forks, closed and merged PRs supported; built from `refs/pull/N/head`) |
| `branch:`   | `branch:main`        | Force branch interpretation        |
| `tag:`      | `tag:v1.0.0`         | Force tag interpretation           |
| `commit:`   | `commit:abc1234`     | Force commit interpretation        |
| `release:`  | `release:v5.6.8`     | Download pre-built GitHub Release assets (skip the build) |

The build checks out exactly the kind of ref that was resolved, so
`branch:v1.0.0` builds the branch even when a tag `v1.0.0` also exists, and
`tag:v1.0.0` builds the tag.

## Local repository refs (`--repo`)

With `--repo <DIR>`, `<GIT_REF>` is resolved in that local clone (read-only,
no GitHub call):

| Input | Resolved as |
|---|---|
| `branch:X` | local branch `refs/heads/X` |
| `tag:X` | tag `refs/tags/X` |
| `commit:X` | commit (7–64 hex, object only) |
| bare `X` | tag `X`, else branch `X`, else any commit expression: `HEAD`, `HEAD~2`, `origin/x`, a SHA (a full SHA is always the commit) |
| `pr:`, `release:`, tag/release keywords, empty, leading `-` | refused: "a local repository build takes a local ref; for a PR, build `pr:N` from the registry repository (forks work), or `gh pr checkout N` first" |

`--uncommitted` (requires `--repo`) adds staged, unstaged and untracked (not
ignored) changes on top of `HEAD`, so the ref must resolve to `HEAD`'s commit.
Untracked symlinks are skipped; symlinks resolving outside the repository
refuse the build, committed ones included; assume-unchanged/skip-worktree
files are built as committed (warning); only committed `.gitattributes` rules
apply to line endings. Local builds are never cached. A clone whose `origin`
is missing or not a `github.com` repository of the plugin repository's owner
(any repository of `wp-media`, any URL form, is trusted), or whose built commit
is a branch tip tracking a PR ref or a remote that is not such a repository,
asks first (`--trust-fork` skips it); see [SKILL.md](../SKILL.md) for the trust
rule and its gaps.

## Other GitHub repositories (`--from-repo`)

Each plugin's registry repository is fixed (`apvm info <plugin>` shows it),
so `<GIT_REF>` alone reaches only it. `--from-repo <OWNER/REPO>` (`apvm
build`, `apvm wp install`; napi `fromRepo`) resolves `<GIT_REF>` in another
github.com repository instead, typically a GitHub Security Advisory temporary
private fork, whose PRs and branches the registry repository can't reach (its
PR numbers are its own):

```sh
apvm build <plugin> pr:N ./out --from-repo <owner>/<repo>
apvm build <plugin> branch:fix ./out --from-repo <owner>/<repo> --trust-fork
apvm wp install -s <site> <plugin> pr:N --from-repo <owner>/<repo>
```

- Input: `OWNER/REPO` only (no URL, host or spaces; one trailing `.git`
  dropped). `pr:`, branches, tags (and tag keywords) and commits resolve in
  that repository; a bare number is a PR first, then a branch; a bare
  version is a tag/branch (never a release). `release:` refs are refused
  (another repository's release assets are prebuilt files nobody reviewed).
- **Trust (owner rule):** a repository owned by the registry repository's
  owner (`wp-media`; exact login, case ignored, decided from GitHub's
  canonical name, never the typed one) is trusted: no question, credentials
  kept. Any other owner's asks `[y/N]` first, naming the repository and the
  commit (or takes `--trust-fork`), and its approved build runs without
  credential variables. A PR in a trusted repository whose head lives in
  another owner's repository still asks, as a fork PR; one yes covers both.
- Never cached (no read, no write); every checkout is pinned to the resolved
  (approved) commit; the clone's directory is named after the registry
  repository, and the checkout must hold the plugin's files.
- **Token:** the GitHub API uses the configured token as usual; git gets it
  only when GitHub says the repository is private. A private repository needs
  a token that can read it, otherwise GitHub hides it: `Repository '<o/r>'
  was not found on GitHub: …`.
- **Advisory forks:** they are private, so they need a token that can read
  them (the advisory's collaborators can). Verified only with a `gh` OAuth
  token (`gh auth login`); classic and fine-grained personal access tokens
  are unverified, and GitHub's docs say integrations, including CI, can't
  access them. Per GitHub's docs, publishing the advisory deletes its fork
  (then: not found): build the fix from the registry repository after
  that. Advisory forks belong to the registry owner, so they are trusted.

## Building from other sources

Code on a non-GitHub remote (GitLab, any git URL), or code you want to build
as checked out locally, is built from a clone you make yourself, with `--repo`
(`apvm build`, or `apvm wp install` to install it on sites). Another GitHub
repository is simpler with [`--from-repo`](#other-github-repositories---from-repo).

```sh
git clone <url> ~/src/plugin-fork                   # with your own git credentials
git -C ~/src/plugin-fork checkout <branch>          # or a PR, if GitHub exposes pull/N/head there:
git -C ~/src/plugin-fork fetch origin pull/N/head:pr-N
git -C ~/src/plugin-fork checkout pr-N
apvm build <plugin> HEAD ./out --repo ~/src/plugin-fork               # asks [y/N]: answer y
apvm build <plugin> HEAD ./out --repo ~/src/plugin-fork --trust-fork  # no terminal (scripts, CI)
apvm wp install -s <site> <plugin> HEAD --repo ~/src/plugin-fork      # or build and install on sites
```

- apvm makes no GitHub call for it (its build steps, e.g. `composer install`,
  may still download packages from GitHub), needs no token and never caches
  it: reaching the fork (e.g. as an advisory collaborator) is up to your
  `git clone`.
- A clone whose `origin` is a repository of the plugin repository's owner
  (e.g. a `wp-media` advisory fork) is trusted: no question, credentials kept
  (unless the built commit's branch tracks a PR ref: that still asks).
- Any other `origin` is untrusted, so the build asks first
  (`… is not a repository of <owner> on github.com (origin: <url>)`), and the approved build
  runs without credential variables (`GITHUB_TOKEN`, `GH_TOKEN`,
  `COMPOSER_AUTH`, `NPM_TOKEN`, `NODE_AUTH_TOKEN`, `SSH_AUTH_SOCK`, …): a build
  step that reads one of them (e.g. registry auth set through these variables,
  a git dependency over the SSH agent) fails. Only these variables are
  removed; it is not a sandbox: the scripts still run as you, with your files
  (`~/.npmrc`, Composer's `auth.json`, SSH keys) reachable.
- The clone must hold the same plugin (`… is not a <plugin> repository: <file>
  missing at the built commit` otherwise).
- `wp install --repo` asks once the plan is confirmed, before any site is
  changed (`-y` never approves it; no terminal: `not_approved`), and refuses
  a path that is no repository (`invalid_input`) before any site.
- napi: `repoPath` (absolute) with `approvedForkCommit` or `trustFork`.

**A fork PR for `apvm wp install`.** `wp install <PLUGIN> <GIT_REF>` asks
`[y/N]` for an untrusted fork PR when the build starts (a terminal), or takes
`--trust-fork` (scripts, CI); `-y` never approves it. Or build it with
`apvm build`, then install the zip (napi: `installBuild()` with
`approvedForkCommit` or `trustFork`):

```sh
apvm wp install -s <site> <plugin> pr:N --trust-fork  # or without it, answer y
apvm build <plugin> pr:N ./out --trust-fork           # or: build, then
apvm wp install -s <site> --zip ./out/<zip>           #     install the zip
```

## Special keyword refs — tags

Tags are sorted by **creation date** (`git tag --sort=-creatordate`).

### Stable (excludes `-alpha`, `-beta`, `-rc`)

| Keyword                | Resolves to                                |
|------------------------|--------------------------------------------|
| `tag:latest-stable`    | Latest stable tag                          |
| `tag:previous-stable`  | Previous stable tag                        |

### Any (includes prereleases)

| Keyword                | Resolves to                                |
|------------------------|--------------------------------------------|
| `tag:latest`           | Very latest tag (any kind)                 |
| `tag:previous-latest`  | Tag right before the latest                |

## Special keyword refs — releases

Fetched from the **GitHub Releases API**. **Drafts are always excluded.**

### Stable (excludes prereleases)

| Keyword                    | Resolves to                                |
|----------------------------|--------------------------------------------|
| `release:latest-stable`    | Latest stable release (non-prerelease, non-draft) |
| `release:previous-stable`  | Previous stable release                    |

### Any (includes prereleases)

| Keyword                    | Resolves to                                |
|----------------------------|--------------------------------------------|
| `release:latest`           | Very latest non-draft release              |
| `release:previous-latest`  | Previous non-draft release                 |

## Practical examples

```sh
# Auto-detected types
apvm build backwpup 123 -v 5.1.0             # PR
apvm build backwpup "#456" -v 5.1.0          # PR via '#'
apvm build backwpup develop -v 5.1.0         # branch
apvm build backwpup v1.0.0 -v 5.1.0          # tag (or branch if tag missing)
apvm build backwpup abc1234 -v 5.1.0         # commit
apvm build backwpup 5.6.8                    # version → release first, then tag/branch

# Explicit prefixes (disambiguation)
apvm build backwpup pr:789 -v 5.1.0
apvm build backwpup branch:main -v 5.1.0
apvm build backwpup tag:v2.0.0 -v 5.1.0
apvm build backwpup commit:3fb4102 -v 5.1.0
apvm build backwpup release:5.6.8            # download pre-built zip (no build tools)

# Tag keyword refs
apvm build backwpup tag:latest-stable -v 5.1.0
apvm build backwpup tag:previous-stable -v 5.1.0
apvm build backwpup tag:latest -v 5.1.0
apvm build backwpup tag:previous-latest -v 5.1.0

# Release keyword refs (BackWPup supports releases)
apvm build backwpup release:latest-stable
apvm build backwpup release:previous-stable
apvm build backwpup release:latest
apvm build backwpup release:previous-latest
```

## Plugin support matrix

| Plugin     | `tag:*` | `release:*` |
|------------|---------|-------------|
| `backwpup` | ✅      | ✅ (downloads pre-built assets) |
| `wp-rocket`| ✅      | ❌ (no pre-built assets published) |
| `imagify`  | ✅      | ❌ (publishes tags but no downloadable assets — use `tag:` instead) |

## How resolution is reported

After the reference is resolved, the CLI prints a `Reference:` line in the
header:

```
Building backwpup from develop
  Version: 5.1.0
  Output: /current/dir
  Reference: branch 'develop' @ 3fb4102
```

For PRs it adds the source branch; a PR from a fork shows the fork's
`owner:branch` instead (its branch is not one of the plugin repo's):

```
  Reference: PR #123 (branch: feature/x) @ abc1234
  Reference: PR #1177 (fork: mauroTabsSpaces:develop) @ a219de9
```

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
`apvm wp install <PLUGIN> <GIT_REF>` asks the same question, once the plan is
confirmed and before any site is changed (`--dry-run` never asks), or takes
`--trust-fork`; `-y` answers the plan's question, never this one. Declined or
no terminal: it fails with `not_approved`, nothing changed (with `--json` the
question goes to stderr). The run log records `build approved: commit <sha7>`.

Every PR (fork or not; open, closed or merged; branch deleted or not) is built
from GitHub's `refs/pull/<N>/head`, at the head commit resolved before cloning,
and HEAD is verified after checkout. A same-repo PR pushed to since it was
resolved builds its new head with a warning (`PR #N moved since it was
resolved; building its current head <sha>`); any fork PR (trusted or not) fails instead (`PR #N:
the fetched refs/pull/N/head doesn't contain resolved commit <sha> (the PR was
pushed to, or GitHub hasn't updated the ref yet); …`): only the resolved commit
is ever built.

A `--repo` build appends the clone's root (`<DIR>` may be a subdirectory):

```
  Reference: branch 'feature-x' @ abc1234 (local: /src/wp-rocket)
  Reference: commit a1b2c3d (local: /src/wp-rocket, + uncommitted changes)
```

A `--from-repo` build appends the repository as typed (the summary shows
GitHub's canonical name):

```
  Reference: branch 'fix' @ abc1234 (repo: <owner>/<repo>)
```

For releases (no commit yet):

```
  Reference: release 'v2.3.0'
```

For commits, the SHA is already in the description, so no `@ <short>` suffix
is appended:

```
  Reference: commit a1b2c3d
```