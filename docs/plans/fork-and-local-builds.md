# Fork PR builds and local-repository builds

Status: **done, released in 3.4.0** (tag `v3.4.0` on `31f3a85`, GitHub release published 2026-12-09 UTC; decisions D1–D11 accepted 2026-11-30, §8) · Target: **3.4.0**, both tracks, released together with [site-deployment](site-deployment.md). Follow-up: [build-sources](build-sources.md) (3.5.0) · Author: Sandy Figueroa

---

## TL;DR

| | |
|---|---|
| **Problem** | PRs from forks cannot be built: apvm checks out the PR's *branch name* on the base repo, and a fork's branch is not there. Worse, when a fork's branch has the same name as a base branch (Imagify PR #1177, fork branch `develop`), apvm **silently builds the base branch** and would cache it as that PR. Merged PRs whose branch was deleted fail too. |
| **Fix (Track A)** | Build every PR from GitHub's `refs/pull/<N>/head`, which exists on the base repo for every PR (fork or not, open, closed or merged), pinned to the PR's head SHA and checked after checkout. No new option; `apvm build wp-rocket pr:9172` just works. |
| **Feature (Track B)** | `apvm build <PLUGIN> <GIT_REF> [OUTPUT] --repo <DIR> [--uncommitted]`: build from a local clone. `GIT_REF` is resolved in that clone (`HEAD`, a branch, a tag, a SHA, `origin/x`). `--uncommitted` adds staged, unstaged and untracked (not ignored) changes on top of `HEAD`. The user's repo is only read; the build runs in a temp clone. Local builds are never cached. NAPI: `repoPath`, `includeUncommitted`. |
| **Deps** | None new. Rust 1.97 / edition 2024, existing workspace crates (tokio 1, tempfile 3, clap 4, octocrab 0.54, napi 3.14.2). System `git` (tested on 2.56). |
| **Trust gate** | Building runs the repo's npm/composer scripts on your machine. Registry repos are trusted. A **fork PR** (§3.1), or a **`--repo` clone whose `origin` is not the registry repo or whose built branch tracks `refs/pull/N/head`** (§4.1), asks `[y/N]` first (default No). Approval covers one run and that exact commit; nothing is stored (D11). Non-interactive: refuse unless `--trust-fork`. NAPI rejects with `ForkNotApproved` / `LocalRepoNotTrusted` unless `approvedForkCommit`/`trustFork` is set. Credential variables (GitHub/registry tokens, the SSH agent) are removed from the environment of untrusted builds, which are never cached. |
| **Phases** | A: P1.1, P1.2 → P1.3 (trust gate) → P1.4, P1.5 → P1.6 (checkout fix). B: P2.1 → P2.2, P2.3, P2.3A (local trust check) → P2.4 → P2.5, P2.6 → P2.7 → P3 (release 3.4.0: both tracks + site-deployment). P1.x and P2.1–P2.3 can run in parallel; P2.3A needs P1.3; P2.4 starts after P1.6 (both edit `run_clone_build`). |

---

## 1. Verified facts

| # | Fact | How verified |
|---|---|---|
| V1 | `checkout_resolved` checks out a PR with `git checkout -B <head_branch> refs/remotes/origin/<head_branch>` (`crates/core/src/commands/build.rs:590`). Only `git fetch --all --prune` runs before it, so `refs/pull/*` are never fetched. | read |
| V2 | Fork PR fails: `apvm build wp-rocket pr:9172` (fork `jay23606:pr-go/9171-…`) → `fatal: invalid reference: refs/remotes/origin/pr-go/9171-…`, after the pre-clone fast path already resolved head `c45bc8f`. | ran (isolated `HOME`/`APVM_CACHE_DIR`) |
| V3 | **Silent wrong build:** `apvm build imagify pr:1177` (fork `mauroTabsSpaces:develop`, head `a219de9`, v2.2.9) printed `Reference: PR #1177 (branch: develop) @ a219de9`, then checked out origin's `develop` (`f31d733`) and built **v2.3.5**. It only failed because of the known upstream Imagify build issue; otherwise the wrong zip would have been delivered and stored under source "PR #1177". Nothing compares HEAD after checkout with the resolved SHA. | ran + debug log |
| V4 | `refs/pull/<N>/head` exists on the base repo and equals the API's `head.sha`: open fork PR 9172 (`c45bc8f`), closed fork PR imagify 1177 (`a219de9`), merged fork PR 9155, merged same-repo PR 9187 whose branch `enhancement/9181-…` is **deleted** (so today it fails too). | `git ls-remote` + `gh pr view` |
| V5 | octocrab 0.54.3 `pulls::Head` has `label: Option<String>` (`owner:branch`), `ref_field`, `sha`, `repo: Option<Repository>` (`None` when the fork was deleted). | source in `~/.cargo/registry` |
| V6 | A local `git clone <path>` copies the whole object store: a commit reachable only from a detached HEAD, with or without `--no-hardlinks`, and from a linked worktree, is present in the clone. **Except from a shallow source:** git then clones through its transport, which copies only what the branches, tags and `HEAD` reach (P2.4 audit). A `--shared`/`--reference` source passes on its `alternates` unless `--dissociate`. | ran (scratch repos) |
| V7 | `git rev-parse --show-toplevel` from a subdirectory or linked worktree returns the work-tree root; `git diff-index -p --binary … HEAD` + `git apply` in the clone reproduces staged + unstaged edits (porcelain `git diff` is **not** usable: it refreshes and rewrites the user's `.git/index` even with `GIT_OPTIONAL_LOCKS=0`, and honors `diff.noprefix`, which breaks `git apply`); `git ls-files -z --others --exclude-standard` lists untracked, non-ignored files. | ran |
| V8 | Builders run no `git` commands themselves (they only exclude `.git` when zipping), but the plugins' own build scripts are opaque, so the build tree must stay a real git checkout. | grep `crates/core/src/build/plugins` |
| V9 | `Repository::clone` runs `git clone <url> <path>` with no `--`. Safe for registry URLs; a local path must be passed absolute (starts with `/` or a drive letter) so it can never look like an option or an scp-style `host:path`. | read |
| V11 | `BuildWorkspace` names the clone dir after the last `/`, `\` or `:` segment of its URL (`git/workspace.rs` `repo_name_from_url`; `repo` if none is usable); WP Rocket splices that path **unquoted** into shell commands (`rsync -av {repo_dir}/ …`, `wpr.rs`). Safe today (registry names only); a user's dir name (`wp rocket`, `x;cmd`) would break or inject. | read |
| V12 | WP Rocket zips with `zip -r` without `-y`, so a symlink in the tree is stored as its **target's content**. | read `wpr.rs` |
| V13 | `git rev-parse --is-bare-repository --show-toplevel` exits 128 in a bare repo; `--is-bare-repository --is-inside-work-tree` exits 0 and prints `true`/`false`. | ran |
| V14 | Build commands run as `sh -c <cmd>` (`cmd /C` on Windows) in the repo dir with apvm's full environment; nothing is removed (`build/runner.rs` `run`; no `.env*` calls in `build/`). A repo's `composer`/`npm` scripts therefore run as the user and see e.g. an exported `GITHUB_TOKEN`. Not reachable for forks today only because fork PRs fail (V2). | read |
| V15 | The CLI already has two identical y/N helpers (`confirm` + `is_yes`/`is_affirmative` in `commands/cache.rs` and `commands/uninstall.rs`; only `y`/`yes` mean yes) and injects the answer in tests (`Console::ask`). | read |
| V16 | `gh pr checkout` of a **fork** PR (imagify #1177) keeps `origin` = `wp-media/imagify-plugin`, creates a branch with `branch.<b>.remote=origin`, `branch.<b>.merge=refs/pull/1177/head`, and its commit is on no `refs/remotes/origin/*`. A fork PR that **allows maintainer edits** (P2.7, wp-rocket #9172) instead gets `branch.<b>.remote` (and `pushRemote`) = the fork's URL and `merge=refs/heads/<b>`: caught as `ForeignTracking`, not `PullRequestCheckout`; both prompt. gh's rule (`pkg/cmd/pr/checkout/checkout.go`, same in v2.40.0 and v2.106.0): `MaintainerCanModify && HeadRepository != nil` → fork remote, else base remote + `refs/pull/N/head`; but when the fork is already a remote of the clone, gh runs `checkout -b <b> --track <forkremote>/<b>` (`ForeignTracking` whatever `MaintainerCanModify`). A **same-repo** PR (#1358) tracks `refs/heads/<branch>`. So `origin` alone can't detect a fork checkout; `merge=refs/pull/*` can (when made by `gh`). | ran (`gh` + git 2.56.1, 2026-11-30) |
| V17 | `git config --get remote.origin.url` exits 1 when `origin` is missing; `git ls-remote --get-url origin` applies `url.<base>.insteadOf` without contacting the remote, but echoes `origin` back when the remote is missing (so check existence with `config` first). | ran |
| V18 | `Project` (`projects/registry.rs`) has `owner` and `repo` (GitHub) plus `repo_url`: enough to compare a normalized `origin` URL against. | read |
| V10 | `RefSource` is converted totally into `apvm_storage::BuildSource` (DB `kind` column); an unknown `kind` is read back as a corrupt row. Adding a `RefSource` variant therefore touches storage and older binaries. | read `storage/src/types.rs` |

---

## 2. Decisions (recommended; change before implementing if you disagree)

| # | Decision | Why | Alternatives rejected |
|---|---|---|---|
| D1 | Fork support is a **fix of `pr:`**, not a new option. | The PR number already identifies the code; `refs/pull/N/head` makes it fetchable. | `--fork owner/repo` (more typing, needs fork access, breaks for deleted forks). |
| D2 | Every PR (fork or same-repo) checks out `refs/pull/N/head`, detached at the API's head SHA; HEAD is verified after checkout. | One code path; also fixes deleted branches (V4) and the race where the branch moved after the API call. | Fork-only special case (keeps the deleted-branch bug, two paths to test). |
| D3 | Local flag is **`--repo <DIR>`** (NAPI `repoPath`). `GIT_REF` stays a required positional, resolved in that repo. | Clear next to `[OUTPUT]` (a "path"); no positional ambiguity; reuses ref syntax. | `--path` (confusable with output); `local:<dir>` ref prefix (no room for a ref, `@`/`:` parsing in paths); optional `GIT_REF` (clap can't disambiguate `GIT_REF` vs `OUTPUT`). |
| D4 | **Local builds never use the cache** (no read, no write). `--repo` + `--warm-cache` is an error; `--no-cache` is accepted and redundant. | A path is not a stable identity; uncommitted trees are not reproducible; no storage/schema change (V10). | Cache clean local commits under `commit:<sha>` (possible later, §7). |
| D5 | Local builds report the ref as `Branch`/`Tag`/`Commit` (existing `RefSource`) plus a new `BuildOutput::local: Option<LocalOrigin>`. | No new `RefSource` variant → no storage impact (V10). | `RefSource::Local` (storage kind, old-binary compat). |
| D6 | `--uncommitted` only on top of `HEAD`: `GIT_REF` must resolve to the repo's `HEAD` commit, else error. | The working-tree diff is relative to `HEAD`; applying it to another commit is guesswork. | Apply to any ref (conflicts, misleading results). |
| D7 | The user's repo is **read-only** to apvm: only plumbing that never writes: `rev-parse`, `diff-index`, `ls-files`, `cat-file`, `clone` (source side), all with `GIT_OPTIONAL_LOCKS=0`. Never porcelain `diff`/`status` (they refresh the index, V7). One exception git can't disable: diffing runs a configured clean filter (`.gitattributes` `filter=`, e.g. git-lfs), which may write under `.git` (`.git/lfs/objects`); the index is never written. | A build tool must never touch a dev's checkout or index. | Building in place / `git worktree add` (writes to the user's repo). |
| D8 | Ship **both tracks in 3.4.0**, together with site-deployment (your decision, 2026-11-30). Track A still lands first on `develop`. | Track A adds `--trust-fork` and NAPI options (a minor release under SemVer); one coordinated release. | Track A alone as 3.3.1 (faster, but a feature in a patch). |
| D9 | **Fork PRs need explicit approval** before anything runs; registry repos (incl. same-repo PRs) are trusted. Approval = full commit SHA, so a push after the prompt is never built unapproved. Gate lives in core, so CLI, NAPI, build and warm can't bypass it. | Build scripts run with the user's permissions (V14). | Prompt only in the CLI (NAPI/warm would bypass it); approve by PR number (a later push would ride on an old approval). |
| D10 | **`--repo` builds ask too** when `origin` is missing or isn't the registry repo, or when the built commit is the tip of a local branch tracking `refs/pull/N/head` (§4.1). Same approval type, flag (`--trust-fork`) and credential stripping as D9. Everything else (own commits, `--uncommitted`) builds without asking. | Catches clones of forks/other copies and `gh pr checkout` of fork PRs (V16) without nagging on the main use case: your own work. Only `origin` counts: fork clones usually also have `upstream` = the registry repo. | No check (old plan); "any remote matches" (toothless for forks); "commit must be on origin" (asks for every unpushed commit); a separate `--trust-repo` flag (two flags for one idea). |
| D11 | **No stored approvals**, for forks or local repos: every run asks again (or uses `--trust-fork`). | A saved "trust this folder/remote/PR" would silently approve whatever lands there later, which is what the gate exists to catch; it would also add a security-sensitive file to protect. Untrusted builds are rare (org clones are trusted; BackWPup disallows forks). | Persisted trust list (later option, §7). |

---

## 3. Track A design — PRs via `refs/pull/N/head`

**Flow change** (inside `run_clone_build`, after the existing clone/fetch/reset):

```
PR:  fetch +refs/pull/N/head:refs/apvm/pull/N   (private namespace: refs/remotes/origin/pull/N collides with an origin branch named `pull`; token-aware)
     target = head_sha if present in the clone; else same-repo PR → refs/apvm/pull/N (+ Warning: "PR #N moved since it was resolved; building its current head <sha7>"), fork PR → error
     git checkout --detach <target>
     verify HEAD == target sha   (else Error::Git — never build a lookalike)
```

- **Model** (`github/models.rs`): `PullRequest` gains `head_label: Option<String>` (`owner:branch`) and `is_cross_repository: bool`, computed from repo **ids** (`head.repo.id` ≠ `base.repo.id`; names are case-sensitive and change on renames). `head.repo` or `base.repo` missing (deleted fork; both are `Option` in octocrab) → cross-repo.
- **Display**: `ResolvedRef::from_pull_request` keeps `git_ref = head_branch` for same-repo PRs; for cross-repo PRs `git_ref = head_label` (fallback `head_branch`). `detailed_description()` → `PR #1177 (fork: mauroTabsSpaces:develop)` vs `PR #9187 (branch: enhancement/…)`. `branch_label` (storage `branch` metadata) follows `git_ref`. `git_ref` is no longer used to check out a PR (doc comment updated).
- **Cache**: unchanged keys (commit + version). The fast path already keys on `head_sha` (V2/V3 logs); post-checkout, the verified HEAD equals it, so the stored commit is now always right.
- **Old cache rows:** a same-name fork PR built before the fix may be stored under the base branch's commit with source "PR #N". Lookups key on commit, so it is never served for the PR; mention it in the 3.4.0 notes (`apvm cache clean --project <p>` removes it).
- **Private repos** (BackWPup): same fetch through the token-aware path; forking is disabled there (`allow_forking: false`) but deleted-branch PRs benefit.

### 3.1 Fork trust gate

Building runs the repo's own scripts (`composer install`, `npm` scripts, `bin/build-zip.sh`) on the user's machine with their permissions (V14). Registry repos are trusted; code from a fork PR is not. So:

```
resolve ref → fork PR?  no  → continue as today
                        yes → approval == Commit(resolved sha) or Any ? continue (credentials stripped, never cached)
                                                                     : Error::ForkNotApproved{pr, fork, sha}   (nothing cloned or run)
```

CLI prompt (stderr, default **No**):

```
⚠  PR #9172 comes from a fork (jay23606/wp-rocket), not from wp-media/wp-rocket.
   Building it runs that fork's npm/composer scripts on this machine, with your
   permissions (files, SSH keys, tokens). Continue only if you trust this code.
   Commit: c45bc8f
Build it? [y/N]
```

- Checked before the cache (a fork PR whose commit is cached still asks: simple and predictable). A fork PR `--warm-cache` is refused before the gate (P1.6: fork builds are never cached, so it gains nothing).
- **Fork builds are never stored in the cache.** Cache keys (project + commit + version) hold no trust: a stored fork build would later be served unapproved to `commit:<sha>` (no fork, no gate) or by partial reuse. Reading the cache for an approved fork commit stays allowed (anything stored at that commit was built from the registry repo).
- Untrusted builds run without the credential variables (`CREDENTIAL_ENV_VARS`: `GITHUB_TOKEN`, `GH_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`, `COMPOSER_AUTH`, `NPM_TOKEN`, `NODE_AUTH_TOKEN`, `SSH_AUTH_SOCK`). Not a sandbox: other variables (cloud credentials), SSH keys, `~/.apvm/config.json`, `~/.apvm/cache` and `gh`'s login stay reachable.
- Fail closed: unknown fork status, non-interactive stdin, or a PR that moved after approval → no build.
- Local builds (`--repo`) use the same approval with their own trigger: §4.1.

## 4. Track B design — `--repo <DIR>`

```
validate request (project, platform, version, --uncommitted needs --repo, --repo excludes warm)
LocalRepo::open(dir)            → absolute work-tree root (rev-parse, two calls: V13)
LocalRepo::resolve(git_ref)     → LocalRef { source: Branch|Tag|Commit, sha }
LocalRepo::trust(project, sha)  → Trusted | Untrusted(reason) → ensure_local_approved (§4.1; nothing cloned or run before)
[--uncommitted] check sha == HEAD; LocalRepo::snapshot(sha) → Overlay { patch, untracked }
BuildWorkspace::with_repo_name(name, <root as UTF-8>, project.repo, token=None) → clone (V6); clone dir named after the REGISTRY repo, never the user's dir (V11)
checkout --detach <sha>; verify HEAD
[--uncommitted] overlay.apply(clone)
identity check (builder's identity files exist)          → else "not a <project> repository"
resolve_version → optional version override → execute_build → collect to OUTPUT
BuildOutput { local: Some(LocalOrigin { repo_dir, uncommitted }), … }   (no cache I/O)
```

**Ref resolution in the local repo** (`LocalRepo::resolve`):

| Input | Result |
|---|---|
| `branch:X` | `refs/heads/X` must exist → `Branch(X)` |
| `tag:X` | `refs/tags/X` → `Tag(X)` |
| `commit:X` | `X^{commit}` → `Commit(full sha)` |
| bare `X` | tag `refs/tags/X` → `Tag`; else `refs/heads/X` → `Branch`; else `X^{commit}` (covers `HEAD`, `HEAD~2`, `origin/x`, SHAs) → `Commit(full)` |
| `pr:`, `release:`, tag/release keywords, empty, leading `-`, contains NUL | error with hint: "a local repository build takes a local ref; for a PR, build `pr:N` from the registry repository (forks work), or `gh pr checkout N` first" |

Lookups (read-only, `GIT_OPTIONAL_LOCKS=0`, `GIT_NO_LAZY_FETCH=1`, `core.fsmonitor=false`; `commit:` goes through the same builder via `expand_commit_with` for consistency, though its plumbing never invokes fsmonitor or lazy fetches): `branch:`/`tag:` check the exact ref with `git show-ref --verify --quiet refs/<ns>/X` first (`rev-parse` alone DWIMs: a branch named `refs/tags/X` would answer `tag:X`), then peel with `git rev-parse --verify --quiet <ref>^{commit}` (no `--end-of-options`, git ≥ 2.30; inputs starting with `-` never reach it); `commit:` (7–64 hex) is object-only (`expand_commit`: `rev-parse --disambiguate` + `cat-file -t`); a bare full 40/64-hex SHA is the object (skips tag/branch). Bare names: tag > branch > commit (remote: commit > tag > branch for hex).

**Uncommitted overlay** (`Overlay`):
- `patch` = `git diff-index -p --binary --full-index --no-ext-diff --no-textconv --no-color --no-renames --no-relative --src-prefix=a/ --dst-prefix=b/ <sha> -- [:(exclude,literal)<submodule>…]` (the checked full SHA, not the name `HEAD`: a later move can't mix states), env `GIT_DIFF_OPTS` and `GIT_{LITERAL,GLOB,NOGLOB,ICASE}_PATHSPECS` removed, `GIT_NO_LAZY_FETCH=1`, streamed to a private temp file (0700 dir, 0600 file on Unix; plumbing: no index refresh; staged + unstaged, incl. deletes, mode changes, binaries). Stat-only changes give no entry. A first `diff-index --raw -z` pass (no content read): changed submodules (mode `160000`) are excluded with a `Warning`; an uncommitted symlink (new mode `120000`, staged or not) that doesn't resolve physically (`canonicalize`, every link followed: lexical checks miss `d -> .` + `x -> d/../secret`) to an existing path inside the root, outside `.git` and not its own directory or an ancestor (zip recursion) **refuses the snapshot** (`Error::LocalRepo`: commit, remove or replace it); in-repo links are applied. The written patch is scanned back: `modified` = its distinct paths, and a symlink it creates that the raw pass didn't check (made in between) refuses the snapshot; after `git apply` and the untracked copies, the clone is walked (outside `.git`, links not followed) **every** symlink is re-checked, committed ones included (uncommitted changes around an unchanged link, e.g. a staged `sub/d -> ../other`, an untracked dir filling a dangling path, a link replaced by a dir, can make it escape; no exemption rule held up), so a repo with a committed link resolving outside it refuses `--uncommitted` (rare; fail closed; the error names the links). Independent of how the patch was written and of index data; all local git commands run with `-c core.ignoreStat=false`. Tracked files marked assume-unchanged/skip-worktree in the source (`ls-files -v`) are reported in one `Warning` (their changes are not included). Link loops inside the tree (`a/l -> ../b`, `b/m -> ../a`) are accepted: a link-following zip may run very long or exhaust resources (as with committed loops), but no outside content is read. Hard links are copied as regular files. Untracked files are opened component by component with `openat(O_NOFOLLOW)` (Unix; Windows: final component only, `FILE_FLAG_OPEN_REPARSE_POINT`) and checked on the handle. Applied with `git apply --whitespace=nowarn` in the clone; failure → error (no partial build).
- `untracked` = `git ls-files -z --others --exclude-standard`; each path must be relative, without `..`, and resolve inside the root (and outside the clone's `.git`). Regular files copied with permissions; directories created as needed. **Untracked symlinks are skipped** with a `Warning` (zipping follows them, V12: `auth.json -> ~/.composer/auth.json` would leak). Entries that are directories (an untracked nested git repo shows as `nested/`) and paths with a `.git` component are skipped with a `Warning`.
- Report: one `BuildEvent::Warning` "Building with uncommitted changes: N modified (P MB patch), M untracked files (U MB); this build is not reproducible and is not cached". Above 5,000 untracked files or 200 MB of untracked files, the warning adds "check your .gitignore". (Not an error: the user asked for it.)

**Identity check**: new `Builder::identity_files(&self) -> Vec<&'static str>`, default = `version_source_files()`; BackWPup overrides with `backwpup.php` (root of `backwpup-pro`). An **empty list is an error** (`Error::LocalRepo`: "builder declares no identity files"), so a future builder can't silently skip the check. Checked in the clone after checkout/overlay. Prevents building `wp-rocket` from an Imagify clone, or from a parent repo that `--repo` resolved to (a plain dir inside a `$HOME` dotfiles repo resolves to that repo's root); the CLI also prints the resolved root.

**Partial/blobless user clones**: a checkout in the temp clone of a commit with missing blobs *succeeds* (git 2.53: files dropped, exit 0), so the commit's objects are listed first (`rev-list --objects --no-walk --missing=print`); any missing → `Error::LocalRepo` with "probably a partial clone; run `git fetch --refetch` or use a full clone".

### 4.1 Local trust check (D10)

Run after `resolve`, before `snapshot`/clone. All reads are plumbing with `GIT_OPTIONAL_LOCKS=0` (D7).

| Check | How | Untrusted reason |
|---|---|---|
| `origin` exists | `git config --get remote.origin.url` (exit 1 → missing, V17) | `NoOrigin` |
| `origin` is the registry repo | `git ls-remote --get-url origin` (applies `insteadOf`, V17) → `parse_repo_url` → `(host, owner, repo)` compared **case-insensitively** with `github.com` + `project.owner` + `project.repo` (V18). Unparseable URL → untrusted (fail closed). | `ForeignOrigin { url }` |
| Not a fork PR checkout (`gh pr checkout` of a fork PR that disallows maintainer edits, when the fork isn't already a remote, or by hand; otherwise gh trips the next row, V16) | `git for-each-ref --format='%(refname)%00%(objectname)' refs/heads` (full name: `%(refname:short)` is `heads/x` beside a tag `x`) + `git config -z --get-regexp '^branch\..*\.merge$'`: any local branch whose tip == built SHA and whose `merge` is `refs/pull/<N>/head` or `/merge` (V16) | `PullRequestCheckout { branch, pr: N }` |
| Not tracking a foreign remote (incl. `gh pr checkout` of a fork PR that allows maintainer edits or whose fork is already a remote, V16) | same branches + `branch.<b>.remote` other than `origin`/`.`: `git ls-remote --get-url <remote>` (insteadOf applied) must be the registry repo; a remote name starting with `-` is foreign without calling git | `ForeignTracking { branch, remote, url }` |

- **`parse_repo_url`** (pure, strict positive grammar so the parsed host is the one curl/ssh connects to): `https://[userinfo@]host[:443]/owner/repo[.git][/]`, `ssh://[userinfo@]host[:22]/…`, `git://host[:9418]/…`, scp-style `[user@]host:owner/repo[.git][/]`; lowercase scheme; userinfo = RFC 3986 unreserved + sub-delims + `:` (scp user: unreserved), not starting with `-` (ssh option). Rejects `%` in userinfo (git decodes `ssh://` before taking the host: `ssh://evil.com%2f@github.com/o/r` reaches evil.com), `?`, `#`, `\`, whitespace/control/non-ASCII anywhere (`https://evil.com#@github.com/o/r` reaches evil.com), a second `@`, other schemes/ports, local paths, `file://`, extra path segments, empty parts. Displayed URLs drop userinfo (before cutting `?`/`#`; a malformed one shows as `***@`).
- **Approval:** reuses `ForkApproval` (P1.3). `Commit(sha)` must equal the built SHA; with `--uncommitted` it still binds `HEAD` (the edits are the user's own). `Deny` + untrusted → `Error::LocalRepoNotTrusted { path, origin: Option<String>, reason, commit }`. A `Commit` of another commit, trusted or not → `Error::LocalApprovalStale { path, approved, current }` (P2.5 audit). Approved untrusted builds run without `CREDENTIAL_ENV_VARS` (`BuildRunner::without_env`, as D9).
- **CLI prompt** (stderr, default No), e.g.:
  ```
  ⚠  /home/me/src/wp-rocket is not a clone of wp-media/wp-rocket (origin: https://github.com/jay23606/wp-rocket).
     Building it runs that code's npm/composer scripts on this machine, with your
     permissions (files, SSH keys, tokens). Continue only if you trust this code.
     Commit: c45bc8f
  Build it? [y/N]
  ```
  `PullRequestCheckout` says "branch 'x' was checked out from PR #N, which may come from a fork"; `NoOrigin` says "has no 'origin' remote". `ForeignTracking` says "has branch 'x' tracking remote 'r' (<url>), which is not the project's repository".
- **Known gaps (documented in help/skill, not a security boundary):** fork code fetched by hand without tracking (`git fetch origin pull/N/head:x`), merged into another branch, checked out as a detached `HEAD` at a PR commit, or an older commit of a PR branch is not detected. A renamed/transferred GitHub repo with an old `origin` URL asks once per run (false positive, safe).

**Errors**: reuse `Error::Git` for git failures; add one variant `Error::LocalRepo { path: PathBuf, reason: String }` for validation (not a dir, not a git work tree, bare repo, non-UTF-8 path, identity mismatch, `--uncommitted` ref ≠ HEAD, partial clone). The napi crate's `core_error_status` (`crates/napi/src/error.rs`) matches every core error exhaustively, so the variant and its `Status::InvalidArg` mapping land together (P2.1). A path that is not in a git repository is `Error::LocalRepo` too (not `RepositoryNotFound`), so every unusable `--repo` path gets one variant with a reason.

---

## 5. Phases

Effort: XS < 1 h · S ≈ half day · M ≈ 1 day · L ≈ 2–3 days. Every phase ends with the full validation suite from `CLAUDE.md` (fmt, clippy `-D warnings`, test, doc), run with `APVM_CACHE_DIR` and `HOME` pointed at temp dirs for any CLI exercise.

### Track A — fork / deleted-branch PRs

#### P1.1 — Fetch a PR head ref · S · easy · Depends: — · Parallel: P2.1–P2.3 · ✅
- **Result:** `Repository::fetch_pull_head` + `pull_head_ref`, `BuildWorkspace::fetch_pull_request`; token redacted from all token-path errors. (The `with_token_remote` URL swap this phase added was later replaced: see §6 "Token leak".)
- **Goal:** `Repository::fetch_pull_head(&self, number: u64, token: Option<&str>) -> Result<()>` fetching `+refs/pull/<N>/head:refs/apvm/pull/<N>`; `BuildWorkspace::fetch_pull_request(n)` passes the workspace token (HTTPS only, same rule as `fetch`).
- **How (as built, superseded):** one token-swap helper with restore-on-error and redacted stderr. Now the token goes through the git command's environment only (`git::auth`; §6 "Token leak").
- **Edge cases:** PR number `0` → error; missing ref → `Error::Git("PR #N head not found on origin")`; token never appears in errors/logs (existing tests cover `fetch_with_token`; add the same for the new path).
- **Tests (`git/testutil.rs` + `repository.rs`):** bare `file://` remote with `git update-ref refs/pull/7/head <sha>` of a commit on no branch; fetch succeeds and `refs/apvm/pull/7` = sha; origin has a branch named `pull` → still succeeds (regression for the namespace choice); missing PR → error; re-fetch after the ref moved updates it (`+`); token path tested with the hermetic `insteadOf` pattern already used in `repository.rs` tests (a `file://` remote never takes the token path): token absent from error text and from the remote URL afterwards.
- **Done:** tests green; no behavior change elsewhere.

#### P1.2 — PR model: fork awareness · S · easy · Depends: — · Parallel: P1.1 · ✅
- **Result:** `PullRequest` fork fields + pure `cross_repository` (fails closed), `ResolvedRef.fork`/`ForkInfo`, `Reference: PR #N (fork: owner:branch)`; its interim refusal of fork PRs (`refuse_fork_pull_request`) was removed by P1.6.
- **Goal:** `PullRequest { head_label, head_repo_full_name, is_cross_repository }` (V5) filled in `GitHubClient::get_pull_request`; `ResolvedRef` gains `fork: Option<ForkInfo { head_repo: Option<String>, head_label: Option<String> }>` (set by `from_pull_request` for cross-repo PRs; the trust gate in P1.3 reads it); `detailed_description` per §3. `ResolvedRef` has ~41 struct literals (mostly tests): add `fork: None` mechanically (no assertion changes).
- **Edge cases:** deleted fork (`head.repo == None`) → cross-repo, label may still be present; missing label → fall back to `head_branch`.
- **Tests:** pure unit tests on a `cross_repository(head_repo_id: Option<u64>, base_repo_id: Option<u64>) -> bool` helper (extract it so it's testable without octocrab structs); `from_pull_request` for same-repo/fork/deleted-fork; description strings. Update existing `from_pull_request_*` tests' fixture builder for the new fields (fixture change only, not assertions).
- **Docs (same change, `CLAUDE.md` rule — the `Reference:` line changes):** `SKILL.md`, `crates/cli/README.md` (fork label), NAPI `JsResolvedRef.git_ref` doc (`owner:branch` for forks).
- **Done:** tests green; CLI shows the fork label in `Reference:` with no other change.

#### P1.3 — Fork trust gate (core) · M · medium · Depends: P1.2 · Parallel: P1.1 · ✅
- **Result:** `ForkApproval` + pure `ensure_fork_approved` (`commands/trust.rs`) gate build and warm in `build_resolved`, after `ReferenceResolved`, before the cache (a fork PR whose commit is cached now needs approval too); `Commit` = full SHA, ASCII case-insensitive; `ForkNotApproved`/`ForkApprovalStale` → napi `InvalidArg` (P1.5: status only; `err.code` is their name); fork builds use `BuildRunner::without_env(CREDENTIAL_ENV_VARS)` (GitHub, GitHub Enterprise, Composer and npm tokens, `SSH_AUTH_SOCK`; audit L1); CLI `Reference:`/summary lines escape GitHub labels (`printable`).
- **Goal:** core refuses to build or warm a fork PR unless the caller approved it (§3.1). Lands **before** P1.6, so fork code can never run on `develop` without the gate.
- **How:** `ForkApproval { Deny (default), Commit(String), Any }` on `BuildRequest` and `WarmRequest` (chainable setter `.fork_approval(..)`). Pure fn `ensure_fork_approved(resolved: &ResolvedRef, approval: &ForkApproval) -> Result<()>`, called in `BuildCommand::execute` right after `ReferenceResolved` is reported and before the cache fast path (so build and warm share it). New errors `Error::ForkNotApproved { pr, head_repo, head_label, commit }` and `Error::ForkApprovalStale { pr, approved, current }`, plus their `Status` arms in napi `core_error_status` (exhaustive match). `Commit(sha)` matches the full resolved SHA only; `head_sha` unknown + `Commit(_)` → stale (can't bind the approval). Fork builds also run with `CREDENTIAL_ENV_VARS` removed from the build commands' environment (`BuildRunner::without_env`), because `runner.rs` passes apvm's whole environment to `sh -c` today (V14).
- **Edge cases:** same-repo PR → no gate; deleted fork / unknown repo ids → fork (P1.2 fails closed); `Any` → never asks; branch/tag/commit refs → no gate (they're on the trusted repo).
- **Reuse:** `ForkApproval` and `without_env` are also used by local builds (P2.3A, D10); name/document them for "code not from the registry repo", not PRs only.
- **Tests:** table test of `ensure_fork_approved` (same-repo × each approval, fork × Deny/Commit(match)/Commit(other)/Commit(short prefix)/Any, fork with no head SHA); runner test (Unix and Windows, in a child process) proving each credential variable isn't visible to a command when stripped and is visible when not; napi status mapping tests.
- **Docs (same change):** `crates/core/README.md` (`ForkApproval`, errors).

#### P1.4 — CLI y/N prompt · S · easy · Depends: P1.3 · Parallel: P1.5 · ✅
- **Result:** `--trust-fork` + `commands/build/approval.rs` (`run_approved`: Deny → ask on a terminal → retry with `Commit(sha)`, Reference line not reprinted; `BuildFailure::NotApproved` for declined / non-TTY / unknown head SHA (only `--trust-fork`) / stale); prompt text escaped with `printable`; asks only when stdin and stderr are terminals; `--trust-fork` help omits `--repo` until P2.5. The `confirm`/`is_yes` merge into `prompt.rs` had already landed (site-deployment). `wp install` gets no `--trust-fork` (not in the plan): a fork PR there stays `build_failed`.
- **Goal:** `apvm build`/`--warm-cache` of a fork PR asks before building (§3.1 message); new flag `--trust-fork` skips the question (scripts/CI). Help text covers both uses: "build code that doesn't come from the registry repository (fork PRs; `--repo` clones of another origin) without asking". Keep the prompt/approve/retry flow in one function that P2.5 extends with the local error.
- **How:** run with `Deny`; on `ForkNotApproved` stop the spinner, print the warning, ask, and on **y** re-run with `Commit(sha)` without reprinting the header. Stdin not a terminal → no prompt, fail with "PR #N is from a fork; re-run with --trust-fork to build it" (exit ≠ 0). On `ForkApprovalStale` → error "PR #N changed since you approved it (abc1234 → def5678); run the command again". Move the two duplicated `confirm`/`is_yes` helpers (`commands/cache.rs`, `commands/uninstall.rs`) into one `crates/cli/src/prompt.rs` and reuse it (behavior unchanged; existing tests move with it).
- **Tests:** prompt text unit test; injected-answer tests (y / yes / n / empty / EOF → only y and yes build); non-TTY path; `--trust-fork` → no prompt; clap: `--trust-fork` accepted with `--warm-cache`.
- **Docs (same change):** `SKILL.md` (flag, prompt, non-interactive error in "Common error patterns"), `crates/cli/README.md`.

#### P1.5 — NAPI approval option · S · medium · Depends: P1.3 · Parallel: P1.4 · ✅
- **Result:** `BuildOptions`/`WarmOptions` `approvedForkCommit` (passed through; the core matches the full SHA) / `trustFork` → `ForkApproval` (`types::fork_approval`; both → `InvalidArg`); `build`/`warmCache` reject through `sites::spawn` with `Rejection::core`: `err.code` `ForkNotApproved` (+ `prNumber`, `headRepo`, `headLabel`, `commit`; message ends with how to approve) / `ForkApprovalStale` (+ `prNumber`, `approved`, `current`), `null` when unknown (`error::core_error_props`, `ErrorProp`: P2.6 adds `LocalRepoNotTrusted` there); `core_error_status` stays `InvalidArg`; `installBuild` takes no approval (none in core's `BuildPackageRequest`) but rejects with the same code and properties.
- **Goal:** Node can't prompt, so a fork PR **rejects** by default with `err.code === 'ForkNotApproved'` and `err.prNumber`, `err.headRepo`, `err.commit`; the caller retries with `approvedForkCommit: '<sha>'` (bound to that commit) or `trustFork: true` (any commit). Both on `BuildOptions` and `WarmOptions`; both set → `InvalidArg`. Stale → `err.code === 'ForkApprovalStale'`.
- **How:** reuse the custom-code mechanism of `ApvmCache` (`crates/napi/src/cache.rs`, `spawn_future_with_callback` + `create_error`). `build`/`warmCache` currently use `env.spawn_future(call.run(..))`; start with a 30-min spike proving a custom code + extra properties reach JS on that path before writing the rest.
- **Tests:** Rust option-mapping tests; Node: both options set → `InvalidArg`; error shape documented in `crates/napi/README.md` with a retry example (a real fork build isn't run in the Node suite).

#### P1.6 — Check out PRs from `refs/pull` · M · medium · Depends: P1.1–P1.5 · ✅
- **Result:** `checkout_resolved(workspace, resolved, reporter)` → `checkout_pull_request` (fetch `refs/pull/N/head`, pin to the head SHA via `Repository::has_commit`, else fetched tip + `Warning` for same-repo / `Error::Git` for forks, `checkout_detached`, `Repository::verify_head`; commits verified too); `refuse_fork_pull_request` removed; fork builds skip post-checkout reuse and the store (`trust::is_cacheable`), and every fork PR warm is refused right after `ReferenceResolved`, before the gate (`Error::Cache`: it gains nothing); labels/titles escaped in the checkout phase message and tracing. Live (2026-12-01): wp-rocket fork PR 9172 built its current head `e6ccede` (pushed since `c45bc8f`), deleted-branch 9187 and open same-repo 9323 built, imagify 1177 checked out `a219de9` (v2.2.9; build fails upstream in strauss), no fork rows in the cache.
- **Goal:** replace P1.2's interim `refuse_fork_pull_request` guard; `checkout_resolved` for `RefSource::PullRequest(n)`: `fetch_pull_request(n)` → pick target (`head_sha` if `git cat-file -e <sha>^{commit}` succeeds, else the fetched ref + `Warning`) → `checkout_detached(target)` → `verify_head(expected)`.
- **How:** `checkout_resolved` needs the workspace (for the token) — pass `&BuildWorkspace` instead of `&Repository`, or add a `pr_fetcher` argument; keep the function small by extracting `checkout_pull_request(workspace, n, head_sha, reporter)`. Add `Repository::has_commit(sha)` and `Repository::verify_head(expected_sha)` (returns `Error::Git("checked out <a> but expected <b>")`).
- **Fixtures:** the two existing tests calling `checkout_resolved(&repo, …)` (`commands/build.rs`, `unverified_commit` cases) are updated for the new signature (argument change only, assertions untouched).
- **Hard requirements (audit M1, P1.3):** (1) **fork builds are never stored in the cache**: skip `cache::store_build` when `resolved.fork.is_some()` (the cache holds no trust; a stored fork build would be served unapproved to `commit:<sha>` or by partial reuse). If this proves to break something, instead mark such rows untrusted and refuse them without a matching approval — decide before implementing. (2) `verify_head(approved sha)` right after checkout, **before** any partial reuse or build step. (3) escape the fork label with `printable` in the `Checking out {}` phase message (the CLI prints phase messages raw) and in the `tracing` lines that show `resolved.git_ref`/`detailed_description()` or the PR title (core `build.rs`), once forks are checked out (audit re-check).
- **Also:** apply `verify_head` to `Commit` checkouts (cheap, same guarantee). Branch/tag checkouts are not pinned (their SHA can legitimately move between resolve and fetch) — leave them.
- **Risk:** this changes every PR build. Mitigate with the tests below plus the manual checks in Done.
- **Tests:** unit tests of `checkout_pull_request` **and of the `checkout_resolved` PR arm** (constructed `ResolvedRef`; `execute` can't be tested hermetically because `BuildCommand` holds a concrete `GitHubClient`) against a `file://` remote: (a) fork-like PR whose ref points at a commit on no branch; (b) PR whose head branch name equals an origin branch (`develop`) → builds the PR commit, not origin's (regression for V3); (c) `head_sha` absent from remote (force-pushed) → same-repo PR: fetched tip + one `Warning`; **fork PR: error** (the approval is bound to that SHA; never build an unapproved commit); (d) `head_sha = None` (defensive; octocrab's `sha` is required) → fetched tip, no warning; (e) `verify_head` mismatch → error, before any reuse or build; (f) an approved fork build (`Any`, a store present) leaves the cache without a row or file for its commit, and a later `commit:<sha>` request of that commit misses the cache.
- **Docs (same change):** `SKILL.md` + `references/git-refs.md` PR row ("forks, closed and merged PRs supported; built from `refs/pull/N/head`"), `crates/cli/README.md`.
- **Done:** tests green; manual, with isolated `HOME`/`APVM_CACHE_DIR`: `apvm build wp-rocket pr:9172 <tmp>` succeeds and `Reference:`/commit = `c45bc8f`; `apvm build wp-rocket pr:9187 <tmp>` (deleted branch) succeeds; one same-repo open PR still builds; `apvm build imagify pr:1177` checks out `a219de9` (debug log `Checked out … at commit a219de9`; the build itself may fail upstream — see memory note on imagify#1289).

### Track B — local repository builds

#### P2.1 — `LocalRepo::open` · S · easy · Depends: — · Parallel: P1.x, P2.2, P2.3 · ✅
- **Result:** `git/local.rs` (`LocalRepo::open`, async, on `git/command.rs`), `Error::LocalRepo` (reason worded after the path: `Local repository '<path>' is a bare repository …`; non-repo dirs use it too, not `RepositoryNotFound`), napi `InvalidArg`.
- **Goal:** new `crates/core/src/git/local.rs`: `LocalRepo { root: PathBuf }`, `open(path) -> Result<Self>`.
- **How:** `std::path::absolute` (not `canonicalize`: avoids Windows `\\?\` paths that git mishandles) → must be a directory → `git -C <abs> rev-parse --is-bare-repository --is-inside-work-tree` (non-zero exit → not a repo; `true …` → bare; `… false` → e.g. inside `.git`) → `git -C <abs> rev-parse --show-toplevel` → `root`; all with env `GIT_OPTIONAL_LOCKS=0`; root must be valid UTF-8 (it becomes the clone "URL"; error otherwise).
- **Tests:** dir OK; subdir → root; linked worktree → worktree root; file path, missing path, non-repo dir, bare repo → `Error::LocalRepo` with the right reason.
- **Also:** add `Error::LocalRepo` here, plus its `Status::InvalidArg` arm in `crates/napi/src/error.rs` `core_error_status` and a test there (the match is exhaustive: without it the workspace doesn't compile).
- **Done:** module compiled, `pub use` from `git/mod.rs`.

#### P2.2 — `LocalRepo::resolve` · S · easy · Depends: P2.1 (same file; can be developed in parallel against a stub) · Parallel: P2.3 · ✅
- **Result:** `git/local/resolve.rs`: `LocalRepo::resolve` → `LocalRef` (pure `classify_local_input` + `lookup`: exact-ref `show-ref` gate, then `rev-parse --verify --quiet --end-of-options` peel; `commit:` via object-only `expand_commit`); refused input → `Error::Git` with the hint, missing ref → `Error::RefNotFound` naming the repo; user input escaped in messages.
- **Goal:** the table in §4 → `LocalRef { source: RefSource, sha: String }`.
- **How:** reuse the prefix parsing ideas from `RefResolver` but not its code paths (they hit GitHub). Keep a pure `classify_local_input(input) -> Result<LocalInput>` (prefix/keyword/validation, unit-testable without git) + an async `lookup(LocalInput)`.
- **Tests:** each table row; ambiguous name that is both tag and branch → `Tag` (documented); `HEAD` on detached HEAD; `origin/x`; short SHA expands; unknown ref → error naming the repo; `pr:1`, `release:x`, `tag:latest-stable`, `-x`, `""` → errors with the hint.

#### P2.3 — Uncommitted overlay · M · medium · Depends: P2.1 · Parallel: P2.2 · ✅
- **Result:** `git/local/overlay.rs` + `overlay/tracked.rs` per §4 (`snapshot`, `Overlay::{apply, warnings, is_empty}`, `OverlayStats { modified, patch_bytes, untracked, untracked_bytes }` + `summary`/`is_large`, `OverlayWarning`, `safe_relative`); skips are returned in `Overlay::warnings()` (core's git layer has no reporter) for P2.4 to emit as `BuildEvent::Warning` with `OverlayStats::summary()`.
- **Goal:** `LocalRepo::snapshot() -> Result<Overlay>`, `Overlay::apply(&self, clone_root) -> Result<OverlayStats>`, `OverlayStats { modified, untracked, bytes }`.
- **How:** §4. Keep path validation (`safe_relative(path) -> Option<&Path>`) and stats as pure functions. All git calls with `GIT_OPTIONAL_LOCKS=0`.
- **Tests:** modified, staged, deleted, renamed, mode change (Unix), binary file, untracked file in a new nested dir, ignored file excluded, untracked symlink skipped + warning, untracked nested git repo skipped + warning, `diff.noprefix=true` in an isolated `GIT_CONFIG_GLOBAL` still applies, clean tree → empty overlay; **source repo untouched**: `.git/index` bytes and mtime and `git status --porcelain` identical before/after `snapshot()`, including after `touch` on a tracked file (the case porcelain `git diff` would rewrite).

#### P2.3A — Local trust check (core) · M · medium · Depends: P1.3, P2.1, P2.2 · Parallel: P2.3 · ✅
- **Result:** `git/local/trust.rs`: `LocalRepo::trust` + pure `parse_repo_url`/`origin_matches`/`pr_checkout_for`/`display_url` (credentials stripped); `ensure_local_approved` in `commands/trust.rs` (shares `approves` with forks; alone, a `Commit` of another SHA is `LocalRepoNotTrusted` too; the pipeline raises `LocalApprovalStale` first, since P2.5); `Error::LocalRepoNotTrusted` → napi `InvalidArg`. As built: `Untrusted` holds `UntrustedRepo { path, origin, reason }` (what the error needs, so `ensure_local_approved` keeps the planned signature); branch tips read with full `%(refname)` (`%(refname:short)` becomes `heads/x` beside a tag `x`); `refs/pull/<N>/merge` counts too; several `origin` URLs → the first (git fetches from it). Audit fixes: strict URL grammar (a `#`/`?` before `@` hid the real host), credentials stripped before cutting `?`/`#`, new `ForeignTracking` reason (its `remote` shown without credentials); re-check: no `%` or leading `-` in userinfo, lowercase scheme.
- **Goal:** §4.1: `LocalRepo::trust(&self, project: &Project, sha: &str) -> Result<LocalTrust>` (`LocalTrust::{Trusted, Untrusted(UntrustedReason)}`, reasons `NoOrigin`, `ForeignOrigin { url }`, `PullRequestCheckout { branch, pr }`) and `ensure_local_approved(trust, sha, approval: &ForkApproval) -> Result<()>`. New `Error::LocalRepoNotTrusted { path, origin, reason, commit }` + its napi `core_error_status` arm (exhaustive match). Not wired into a build yet (P2.4).
- **How:** keep the decisions pure and git-free: `parse_repo_url(url) -> Option<RepoId { host, owner, repo }>` (lowercased), `origin_matches(origin: Option<&RepoId>, project) -> bool`, `pr_checkout_for(sha, branches: &[(name, tip)], merges: &[(name, merge_ref)]) -> Option<(branch, pr)>`; one thin async fn does the three git reads (§4.1 table). Branch names in `branch.<name>.merge` keys may contain dots: parse the key by stripping the `branch.` prefix and `.merge` suffix, not by splitting on `.`. `refs/pull/<N>/head` with non-numeric or zero N → ignored (not a PR checkout).
- **Edge cases:** origin URL with `insteadOf` alias (V17); `origin` missing; `origin` = local path / `file://` → untrusted; mixed case owner/repo → trusted; `.git` suffix and trailing `/` → trusted; extra path segments (`github.com/wp-media/wp-rocket/extra`) → untrusted; other host (`gitlab.com/wp-media/wp-rocket`) → untrusted; any git read failing → error (fail closed, never "trusted").
- **Tests:** table tests of `parse_repo_url` (each accepted/rejected form), `origin_matches`, `pr_checkout_for` (tip match, tip mismatch, same-repo `refs/heads/x` merge, dotted branch name, invalid PR number), `ensure_local_approved` (Trusted × each approval; Untrusted × Deny/Commit(match)/Commit(other)/Any); scratch-repo tests of `trust()` reproducing V16 with plain git (`git config branch.x.merge refs/pull/7/head`), an `insteadOf` alias in an isolated `GIT_CONFIG_GLOBAL`, no origin; **source untouched** (as P2.3).
- **Docs (same change):** `crates/core/README.md` (error, trust check).

#### P2.4 — Core pipeline · L · medium-hard · Depends: P1.6, P2.1–P2.3A · ✅
- **Result:** `commands/local_build.rs` (`LocalSource`, `LocalOrigin`, `run_local_build` per §4; `execute` dispatches after step 1; `Apvm::build` doesn't open the cache for it; a local warm through `BuildCommand` is `Error::Cache`), `BuildRequest::local` + `BuildOutput::local`, shared post-checkout steps in `commands/checked_out.rs` (`resolve_version`, `build_checked_out`; `run_clone_build` unchanged in behavior), `Builder::identity_files` (BackWPup `backwpup.php`), `BuildWorkspace::{with_repo_name, restrict_to_owner, clone_local}`, `git/local/clone.rs` (`clone_into`: `-c clone.rejectShallow=false clone --config core.autocrlf=false --config core.eol=lf --config core.attributesFile= --no-hardlinks --dissociate --no-checkout --origin origin`, no token, `origin` removed; only a shallow partial source's clone failure gets the combined hint, as a likely cause ("if that reports missing objects"); `check_out_in`: missing commit/objects → shallow, partial or combined hint, as git 2.53 checks out a partial commit with exit 0 and files dropped; then `verify_head`); `core.fsmonitor=false` on every git command in the user's repo (`commit:` routed too for consistency; its plumbing never invokes it); HEAD read before the build. `resolve.rs` peels without `--end-of-options` (git ≥ 2.30; leading `-` refused). Tests: `tests/local_build_e2e.rs` (29, incl. credentials stripped and global `clone.defaultRemoteName`/`clone.rejectShallow`/`core.autocrlf`+`core.eol`+global attributes set in child processes, cache never opened, source untouched), clone/workspace/helper units. Release notes: new public fields on `BuildRequest`/`BuildOutput` break external struct literals.

#### P2.5 — CLI `--repo` / `--uncommitted` · S · easy · Depends: P2.4, P1.4 · ✅
- **Result:** `BuildArgs { repo, uncommitted }` (`--repo <DIR>` conflicts with `--warm-cache`; `--uncommitted` requires it; relative to the CWD), "Local repository" help section, `Reference: … (local: <root>[, + uncommitted changes])`, `Source: not cached (local build)`; `LocalRepoNotTrusted` goes through P1.4's flow (`approval/local.rs`: §4.1 prompt per reason, non-TTY → `--trust-fork`, declined); `--trust-fork` help restored. Audit: a `Commit` approval must name the resolved commit even for a trusted repository (core `Error::LocalApprovalStale { path, approved, current }`, refused before trust/clone/run, CLI never re-asks); `--uncommitted`'s HEAD rule checked before the trust check. Docs: CLI README, SKILL.md, `references/git-refs.md`.

#### P2.6 — NAPI · S · easy · Depends: P2.4 · Parallel: P2.5 · ✅
- **Result:** `BuildOptions.repoPath` (must be absolute) / `includeUncommitted` (needs `repoPath`; both → `InvalidArg`), `JsBuildOutput.local { repoPath, uncommitted }`; `err.code` `LocalRepoNotTrusted` (+ `repoPath`, `origin`, `reason` `noOrigin|foreignOrigin|pullRequestCheckout|foreignTracking`, `commit`) and `LocalApprovalStale` (+ `repoPath`, `approved`, `current`), both `InvalidArg` with a static retry hint; approval via `approvedForkCommit`/`trustFork`. The core's non-local-ref hint is front-end-neutral. Tests: `error.rs`/`types.rs`/`apvm.rs` units, offline Node tests in `__tests__/apvm.test.ts`; napi README.

#### P2.7 — Manual acceptance · XS · easy · Depends: P2.5 · ✅
- **Result:** all checks pass: trusted build with no prompt; fork PR checkout prompts (`ForeignTracking`: #9172 allows maintainer edits, V16), **n** builds nothing, **y** builds `e6ccede`; `--uncommitted` includes the edit and the untracked file; `ForeignOrigin` prompts; non-TTY refuses naming `--trust-fork`; clone untouched; cache empty.
- With isolated `HOME`/`APVM_CACHE_DIR`, in a `wp-media/wp-rocket` clone: `apvm build wp-rocket HEAD <tmp> --repo <clone>` on `develop` builds with no prompt; `gh pr checkout 9172` → same command asks (`ForeignTracking`: #9172 allows maintainer edits; `PullRequestCheckout` for a fork PR that doesn't, when the fork isn't already a remote), **n** builds nothing, **y** builds `e6ccede` (PR 9172 was pushed to since `c45bc8f`); edit a file → `--uncommitted` zip contains the edit; `git remote set-url origin https://github.com/jay23606/wp-rocket` → asks (`ForeignOrigin`), then restore it; the clone's `git status` is unchanged by apvm; cache dir has no new builds.

#### P3 — Release 3.4.0 · XS · easy · Depends: P1.6, P2.5–P2.7 (+ site-deployment, already on `develop` since 2026-12-01; released together) · **Done 2026-12-09**
- **Goal:** version bump per the established checklist (Cargo.toml, Cargo.lock workspace crates, package.json, package-lock.json root fields, SKILL.md version line; the skill version test enforces it).
- **Release notes** (hand-written, no co-author) must say: fork / deleted-branch PRs now build (fork PRs ask first; `--trust-fork`, NAPI `approvedForkCommit`/`trustFork`, `ForkNotApproved`); `resolvedRef.gitRef` is `owner:branch` for fork PRs; old mislabeled cache rows (§3); `--repo`/`--uncommitted` and when they ask (§4.1); new public fields on `BuildRequest`/`BuildOutput` (P2.4). They must also cover site-deployment (remote plugin management over SSH: `apvm server`/`site`/`group`/`wp`, napi `SiteInventory` and the site operations); source: [site-deployment.md](site-deployment.md) (TL;DR, §5, §11), the root and crate READMEs, `references/sites.md`.
- **Release steps:** (1) after both plans are merged and CI on `develop` is green, tag `v3.4.0` (annotated) on `develop`'s CI-made "chore: update NAPI binaries" commit for the bump (`release-cli.yml` header) and push it; (2) let `release-cli.yml` create the release, then verify its assets (5 binaries match `checksums.txt`, a downloaded binary's `--version` prints 3.4.0); (3) replace the auto-generated body: `gh release edit v3.4.0 --notes-file <file>`, human-sounding: short intro, highlights by what users notice, other fixes, a Node/TypeScript section, "worth knowing before you upgrade", compare link `v3.3.0...v3.4.0`. Fact-check every "before/after" claim against the previous tag (`git show v3.3.0:<path>`). No co-author lines in commits or notes.
- **Done:** validation suite + `npm test` green; release assets verified; notes edited.

---

## 6. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Fork PR runs untrusted npm/composer scripts as the user (files, SSH keys, tokens) | Trust gate (P1.3–P1.5): y/N per commit, fail closed when unsure (unknown repo, non-TTY, stale approval); credential variables stripped from the build env; fork builds never cached. Not a sandbox: an approved fork can still read your files — the prompt says so. |
| P1.6 changes how **every** PR is checked out | Pinned SHA + `verify_head`; hermetic regression tests (incl. V3); manual builds of a fork PR, a deleted-branch PR and a normal PR before release. |
| `refs/pull/N/head` not served (non-GitHub remote, mirrors) | All registry repos are GitHub; missing ref → explicit error naming the ref. |
| Token leak in the new fetch | One shared token-swap helper with restore-on-error; tests assert the token is absent from errors and the remote URL afterwards. **Superseded** (fix/git-token-header): the swap could leave the token in `.git/config` (cancel/kill), exposed it in argv and handed it to credential helpers; the token now goes only in each git command's environment as an `extraheader` scoped to the configured host, with `followRedirects=false`, for private projects only, and git ≥ 2.31 checked (`git::auth`); no URL swap. |
| apvm modifies the user's repo | Plumbing only (`diff-index`, not `diff`: V7), `GIT_OPTIONAL_LOCKS=0`, build in a temp clone; tests assert index bytes/mtime and status unchanged, incl. after `touch`. |
| Shell injection / broken builds via the user's dir name | Clone dir named after the registry repo (`with_repo_name`, V11); test with `my repo;x`. |
| Untracked secrets (`.env`, `auth.json` not in `.gitignore`) packaged into the zip with `--uncommitted` | Opt-in flag; warning lists counts; docs state that untracked, non-ignored files are included; untracked symlinks skipped (V12). Builders' zip exclusion lists still apply. |
| Huge untracked trees (missing `.gitignore` for `vendor/`, `node_modules/`) | Size/count warning; overlay is a copy into a temp dir that is always cleaned up. |
| Windows paths | `std::path::absolute` (no `\\?\`), UTF-8 requirement, registry-named clone dir; cross-platform unit tests for naming; NAPI Windows CI runs the Node validation tests. A full local build is only e2e-tested on Unix — P2.7 adds one manual Windows run if a Windows machine is available, else release notes say "Windows: lightly tested". |
| Silent misuse (`--repo` of another plugin) | `identity_files` check after checkout. |
| `commands/build.rs` grows further | Local pipeline in its own module; shared post-checkout helper extracted (P2.4). |
| Untrusted code in a `--repo` clone builds without asking | §4.1 check (D10), fail closed on unparseable URLs and git errors. Heuristic, not a boundary: hand-fetched/merged fork code isn't detected — help, skill and README say so. |
| False prompts on legit clones (alias remotes, renamed repos) | `insteadOf` applied (V17), case-insensitive compare, `.git`/`/` tolerated; `--trust-fork` for scripts; a persisted trust list stays a later option (§7). |
| Release coupling with site-deployment (both in 3.4.0, D8) | Each phase lands on `develop` independently and keeps it releasable; P3 is the only joint step. |
| Overlap with site-deployment, merged into `develop` at `9640d19` (2026-12-01): it changed `git/repository.rs`, `git/remote.rs`, `build/runner.rs` and added `git/command.rs` | Branch from current `develop` and build on its `git/command.rs` instead of adding parallel git helpers. |

## 7. Out of scope / later

Follow-ups (fork approval and `--repo` for installs, other GitHub repos, non-GitHub remotes): [build-sources](build-sources.md).

- Caching clean local commits (`commit:<sha>`), or `--warm-cache` with `--repo`.
- Building from an arbitrary remote URL / fork remote (`--remote`), now unnecessary for PRs.
- Submodules (not used by any registered project; remote builds don't init them either).
- Local builds in the site-deployment `build → install` flow (can reuse `LocalSource` later).
- Persisted trust (`trusted-remotes` config key) if the §4.1 prompt proves annoying (rejected for now, D11).

## 8. Audit log (2026-11-10)

Adversarial audit; every finding re-verified before fixing. Fixed in this revision: porcelain `git diff` rewrites the user's index → `diff-index` (V7, D7); user dir name used as clone dir → shell injection in WP Rocket commands and Windows path breakage → `with_repo_name` (V11); `diff.noprefix` broke the patch → `diff-index`; untracked symlinks followed by `zip` → skipped (V12); `refs/remotes/origin/pull/N` collides with a branch named `pull` → `refs/apvm/pull/N`; `Error::LocalRepo` breaks napi's exhaustive match → mapped in P2.1; skill/README updates moved into the phases that change output (`CLAUDE.md` rule); bare-repo detection needs two `rev-parse` calls (V13); cross-repo by repo id, both repos optional; P2.4 sequenced after P1.3; token redaction in the shared fetch helper; empty identity list is an error; nested repos and partial clones handled; napi version 3.14.2; release-note items. Checked correct by the audit: V1–V10, fork contents readable pre-clone, clap ids, error variants, test locations, 3.3.1 can be cut from `develop` without site-deployment code.

Revision 2026-11-23 (your review): added the fork trust gate (D9, §3.1, P1.3–P1.5); old P1.3/P1.4 renumbered to P1.6/P1.7; fork PRs whose approved SHA is gone now error instead of falling back to the current head.

Revision 2026-11-30 (your review): D1–D9 accepted; both tracks ship in 3.4.0 with site-deployment (D8; old P1.7 release phase folded into P3); `--repo` trust check added (D10, D11, §4.1, P2.3A; V16–V18 verified with `gh pr checkout` on imagify #1177/#1358); site-deployment overlap risk added. No open questions remain.
