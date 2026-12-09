# Build sources: fork approval for installs, local clones for installs, other GitHub repos

Status: **P0 done; decisions accepted, S16 (owner trust) added by your decision** (2026-12-09). Next: P1.0. Target **3.5.0** (3.4.0 was released 2026-12-09 UTC from `develop`'s HEAD: F1). Follows [fork-and-local-builds](fork-and-local-builds.md): C–E come from its [§7](fork-and-local-builds.md#7-out-of-scope--later); B from the documented limit "`apvm wp install` can't approve" (`crates/cli/README.md`).

## TL;DR

- **B (go):** `apvm wp install <PLUGIN> <GIT_REF> --trust-fork` and the same y/N prompt as `apvm build`, asked when the build starts (after the plan is confirmed); napi `installBuild` gets `approvedForkCommit`/`trustFork`. Refusals get the new stable code `not_approved` (today `build_failed`).
- **D (go):** `apvm wp install … --repo <DIR> [--uncommitted]` and napi `installBuild` `repoPath`/`includeUncommitted`, reusing the local pipeline and its trust check.
- **Owner trust (S16, your decision):** any github.com repository owned by the registry repo's owner (`wp-media` for every plugin) is trusted, no prompt: fork PRs, `--from-repo` targets and local `--repo` clones, whatever the URL form (HTTPS, SSH, scp-like, `git://`). Exceptions: local branches tracking `refs/pull/N/*` and PRs whose head is outside the owner stay gated. Phase P1.0.
- **C (go):** `--from-repo <OWNER/REPO>` (napi `fromRepo`) builds a registered plugin from another github.com repository, mainly GitHub Security Advisory temporary private forks (verified they exist, are private, and serve their PRs: §2.2). A target of another owner is untrusted and asks first; every target is never cached, gets the token only if private, and is pinned to the resolved commit.
- **E (no-go, deferred):** non-GitHub remotes would need a second ref resolver, a host trust model and a credentials story; D (clone anywhere, then `--repo`) already covers them.
- **F stays rejected:** no user-managed or persisted trust; S16 is the only built-in rule.
- Phases: P1.0 (owner trust) → P1 (B) → P2 (D) → P3 (C) → P4 (release). Each sub-phase is small and reviewable alone. Audited 2026-12-08 (§8).

## 1. Context and goal

`apvm build` and napi `build` can build fork PRs (gated, D11 of the previous plan: no stored approvals) and local clones (`--repo`). The site-deployment install path cannot, and builds come only from each project's fixed GitHub repo. Goal: let users install what they can build (B, D) and build from other GitHub repos (C) without weakening the trust model.

## 2. Verified facts

No advisory ids, private repo names or tokens are recorded here.

### 2.1 Code and releases

| # | Fact | How verified |
|---|---|---|
| F1 | `v3.4.0` is tagged on `develop`'s HEAD (`31f3a85`) and published as a GitHub release on 2026-12-09 (UTC). New work ships as **3.5.0**. | `git tag`, `gh release view` |
| F2 | B failure path: CLI `BuildEngine::bind` → CLI `ApvmPackager::make` (`cli/…/wp/install/build.rs`) → `Apvm::build_package` → `build_selected` (napi: `Apvm::install_build` → core `ApvmPackager` → `build_selected`) → `Apvm::build` → `BuildCommand::execute` → `ensure_fork_approved` with `ForkApproval::Deny` (`deploy.rs` `build_request` sets none) → `ForkNotApproved`, mapped to `build_failed` by `deploy::error_code` (unit test `deploy/tests.rs`, "A fork PR nothing here can approve"). Live: `apvm build wp-rocket pr:9172` with no terminal prints `Reference: PR #9172 (fork: …) @ e6ccede` and fails `PR #9172 is from a fork; re-run with --trust-fork to build it` before cloning. A live `wp install` of a fork PR was **not** run: it needs a reachable WordPress site (with no site to act on, nothing is built). P1.2 adds a hermetic test of that path. | read, test, ran (isolated `APVM_CACHE_DIR`/`APVM_INVENTORY`) |
| F3 | `wp install` builds in `Engine::bind` (`BuildEngine::bind` → `Packager::make`), after the plan's confirmation and before `apply`. Site locks are taken only in `apply` (`SiteManager::apply` → `apply_site` → `SiteLock::acquire`), and apply re-reads each site before every step (`state_drifted`). So a prompt at build time holds no site lock. | read `wp/lifecycle.rs`, `wp/install/build.rs`, `sites/src/manager.rs`, `ops/apply.rs` |
| F4 | Credential stripping already applies on the install path: the same `run_clone_build` sets `strip_credentials: trust::strips_credentials(&resolved)`. Local builds strip for an untrusted repo (`local_build.rs`). | read |
| F5 | Install takes one build (`build: Option<SourceArgs>`, `wp/install.rs`; napi one `project`/`gitRef`). `trust_fork`, `repo` and `uncommitted` live in `BuildArgs`, not in the shared `SourceArgs`, and `--repo` there has `conflicts_with = "warm_cache"`. | read `commands/build.rs` |
| F6 | The plan's `Source` line resolves nothing (`source_text`, `wp/install/build.rs`). Fork status and commit are known only once the build resolves the ref. | read |
| F7 | `commands/build/approval.rs` `run_approved(trust, registry, ask, attempt)` is generic over the attempt: Deny → on `ForkNotApproved`/`LocalRepoNotTrusted` ask (only if stdin and stderr are terminals, `ask_if_visible`) → retry once with `Commit(sha)`; stale → `BuildFailure::NotApproved`. Reusable by the CLI `ApvmPackager` (same borrow/async shape as `apvm build`), but `mod approval` is private (`commands/build.rs:10`). | read |
| F8 | napi `installBuild` options are checked against `KEYS` + `BUILD_KEYS` (`sites_install_build.rs`): unknown keys are rejected. `types::fork_approval` maps `approvedForkCommit`/`trustFork` (both → `InvalidArg`). `buildFromPr(project, prNumber, outputDir, version?, variants?, onProgress?)` is positional. | read |
| F9 | `deploy::error_code` falls back to `build_failed` for `LocalRepo` (user-fixable; napi already maps it to `InvalidArg`), `LocalRepoNotTrusted`, `LocalApprovalStale` and the fork errors. `apvm_core::Error` is **not** `#[non_exhaustive]`, so a new variant breaks external exhaustive matches (precedent: 3.4.0 added several in a minor). napi `core_error_status` is exhaustive. | read `deploy.rs`, `error.rs`, `napi/src/error.rs` |
| F10 | The build reads the registry repo identity in `commands/build.rs` only: `execute` (token check, early resolve: `owner`, `repo`, `has_releases`), `fetch_and_detect_version` (`owner`, `repo`), `resolve_reference` (`repo_url` + `git_token` for `RemoteGit`, `RefResolver::new(github, owner, repo)`), `run_clone_build` (`BuildWorkspace::new(name, repo_url, git_token)`, "Cloning {repo_url}", then `checkout(default_branch)` + `pull` before the ref's checkout), `download_release` (`owner`, `repo`, `has_releases`). `git_token` returns the token only when `project.is_private`; the private-repo token check (`PrivateRepoNoToken`) runs on the registry project before anything else. Caching: the fast path checks `self.store` and `no_cache` (not `caching_enabled`); the post-build **store is gated only on `trust::is_cacheable(&resolved)`** (deliberately not on `--no-cache`). `pull_request_target` errors on a missing approved head only when `is_fork`; a same-repo PR falls back to the moved tip with a warning. `Project` is not `Clone` (`builder: Box<dyn Builder>`). | grep |
| F11 | `BuildWorkspace::new` names the clone dir after the URL's last segment; `with_repo_name` (used by local builds) names it after the registry repo (V11 of the previous plan: WP Rocket splices it unquoted into shell commands). Registry builds don't call `restrict_to_owner`; local builds do. | read `git/workspace.rs`, `local_build.rs` |
| F12 | Branch and tag checkouts are not pinned (`checkout_resolved`: `checkout_origin_branch` / `checkout_tag`); commit and PR checkouts are (`verify_head`). A clone fetches only `refs/heads/*` and tags, so `commit:<sha>` of a commit reachable only from another repo of the fork network fails at checkout (`expand_commit`), even when the commits API resolved it (A8). | read |
| F13 | `RemoteGit` resolves branches/tags/HEAD with `git ls-remote <url>` (no `--`, URL from the registry); PRs, commit checks, releases and pre-clone version reads use the GitHub API; `get_file_content` and asset downloads hardcode `https://api.github.com` (ignore the test client's `base_uri`). `git::auth::https_scope` scopes the token header to any `https` host. | read `git/remote.rs`, `github/client.rs`, `git/auth.rs` |
| F14 | `github/fake.rs` answers **every** request with one status: no route returns JSON, so pipeline tests that need a PR or repo answer need a richer fake. | read |
| F15 | Toolchain here: rustc 1.100.1, git 2.53.0; workspace pins as in §4. | ran |

### 2.2 Advisory-fork check (2026-12-08, GitHub API and git, as a user with admin on the repos)

| # | Fact |
|---|---|
| A1 | Temporary private forks exist for two of the three registry repos (draft and closed advisories). BackWPup's advisory list is not readable (404). |
| A2 | Repo metadata of the fork: `private: true`, `fork: false`, **no `parent`/`source`**, owner = the registry repo's owner, name = registry name + advisory id, `allow_forking: false`. So it can't be recognized as a fork of the registry repo from metadata; S16's owner rule trusts it (intended). |
| A3 | Anonymous: repo API 404, HTTPS `ls-remote` refused. |
| A4 | `GET /repos/{fork}/pulls/{n}` works; `base.repo` = the **registry** repo, `head.repo` = the fork, so `cross_repository` is true (the existing fork gate fires too). The same number on the registry repo is 404: PR numbers belong to the fork. |
| A5 | The fork serves `refs/pull/{n}/head` = the API's `head.sha`, over SSH and over HTTPS with the token as the `x-access-token` Basic `extraheader` apvm uses (a `gh` OAuth token). |
| A6 | The fork's commits and contents APIs answer for the PR head. Its branches API works; its **tags API returns 404**. |
| A7 | Forks of **closed** advisories still exist and are readable. No published advisory with a fork was available: GitHub's docs say "Publishing a security advisory deletes the temporary private fork" (when is not stated) — unverified here. Docs: "integrations, including CI, cannot access temporary private forks"; nothing on classic vs fine-grained PATs. Verified only with a `gh` OAuth token; **classic and fine-grained PATs are unverified**. |
| A8 | The registry repo's commits API (anonymous) answers 422 for an unmerged advisory head (not exposed), and 200 for one already merged into the public network. A `git fetch <registry> <sha>` of such a merged commit works. apvm never fetches by SHA (F12). |
| A9 | GitHub docs (2026-12-09): "collaborators on the security advisory can access the temporary private fork"; "Collaborators have write permissions to the security advisory"; "Anyone with write permissions to a security advisory can collaborate on a patch by committing changes to a temporary private fork". Users are added by name; whether non-members can be added is not stated (likely, e.g. the reporter): unverified. |

## 3. Decisions (for your acceptance)

| # | Decision | Why | Rejected |
|---|---|---|---|
| S1 | **B, C, D go; E no-go (deferred).** C revisits D1 of the previous plan (`--fork owner/repo` rejected): PRs of advisory forks can't be reached from the registry repo (A4), so they need a repo selector; registry-repo PRs keep D1. | E needs a second resolver for PRs/commits/releases, a host trust model and credentials, for repos apvm doesn't register; D covers "clone anywhere, build it". | E now. |
| S2 | B asks **when the build starts** (in `bind`, after the plan's confirmation), reusing `run_approved`. `--dry-run` builds nothing, so it never asks; the `Source` line is unchanged. With `--json` the question goes to stderr (stdout stays JSON) under the same terminal rule. | The commit is known only once resolved (F6); a plan-time lookup would still need the build-time gate. No site lock is held (F3). | Resolve the PR before the plan (extra API call, two answers that can disagree). |
| S3 | `wp install --trust-fork` = `ForkApproval::Any`, as in `apvm build`. **`-y` never implies code trust.** | One meaning per flag; `-y` answers the plan's question, not "run this code". | Commit-only approval for installs (no way to type it). |
| S4 | New stable code **`not_approved`** for `ForkNotApproved`, `ForkApprovalStale`, `LocalRepoNotTrusted`, `LocalApprovalStale`, the new `SourceRepo*` errors and the CLI's declined / non-interactive refusals. `LocalRepo` → `invalid_input`. | Scripts can tell "pass `--trust-fork`" from a broken build. Behavior change of `--json`/run-log codes: release notes. | Keep `build_failed`. |
| S5 | napi `installBuild` takes `approvedForkCommit`/`trustFork` (rejections keep their JS codes: `ForkNotApproved`, …). **`buildFromPr()` stays without approval** (positional API; `build()` has it); docs say so. | Small API, no positional churn. | New `buildFromPr` parameter. |
| S6 | D: `wp install` gets `--repo <DIR>` / `--uncommitted` with `apvm build`'s meaning (relative to the CWD, never cached, same trust check and `--trust-fork`). The CLI opens the repo before any site is contacted (a bad path fails as `invalid_input` without probing sites); napi opens it at build time, after planning (as `build()` does), documented. napi `installBuild`: `repoPath` (absolute) / `includeUncommitted`. | Same feature, same words. | New flag names. |
| S7 | C syntax: `--from-repo <OWNER/REPO>` (napi `fromRepo`), github.com only, no URLs. Accepted: `OWNER` 1–39 of `[A-Za-z0-9-]`, no leading `-`; `REPO` 1–100 of `[A-Za-z0-9._-]`, checked **after** stripping one trailing `.git`, not empty/`.`/`..`; exactly one `/`. The canonical name is the API's `full_name` (absent → error; re-checked with the same parser), used for the clone URL `https://github.com/<full_name>.git`. | No host choice means no token host to check; strict input never reaches git as an option or path. | URLs, GHE (no host setting exists). |
| S8 | C trust: a target owned by the registry owner is trusted (S16, decided from the API's canonical `full_name`, never the typed value); **any other** target is untrusted. A target equal to the registry repo (case-insensitive `full_name`) is refused (`invalid_input`: "drop --from-repo"). New errors `SourceRepoNotTrusted { repo, reference, commit }` / `SourceRepoApprovalStale { repo, approved, current }`; same approval type and `--trust-fork`; the prompt names the repo and commit. | Other owners' code is unreviewed; metadata can't prove ancestry (A2). | Reusing `ForkNotApproved` (PR-shaped fields). |
| S9 | C cache: **no read, no write** (like `--repo`). | Simple, clear provenance ("Source: not cached"). | Reading hits at the same commit (safe, but mixed provenance in output). |
| S10 | C token: the API client uses the configured token as today; **git gets it only when the API says the target is `private`**. Metadata 404 → `SourceRepoNotFound { repo }` (`invalid_input`) saying a private repo needs a token with access to it; 401/403 (bad token, rate limit, SSO) propagate as GitHub errors with their own message. For C the private-repo token check (`PrivateRepoNoToken`) applies to the **target**, not the registry project. | A4–A5; never send the token to a public target via git. | Always send it. |
| S11 | C refs: `pr:`/branch/tag/commit (incl. tag keywords) are resolved **in the target**; bare numbers keep "PR first, then branch". `release:` and version-as-release are refused (`invalid_input`; syntactically by the CLI/napi readers before any site, and again in core): release assets of another repo are prebuilt binaries the build gate never sees. **Every** checkout in a target (branch, tag, and PRs, same-repo or not) is **pinned** to the resolved (approved) SHA and verified (`verify_head`); a missing SHA is an error, never the moved tip. | The approval binds a commit; F12 shows branches/tags aren't pinned today. | Allowing releases. |
| S12 | C isolation: clone dir named after the registry repo (`with_repo_name`), workspace `restrict_to_owner`, builder `identity_files` checked after checkout (as local builds), credentials stripped for an untrusted target. `BuildOutput.from_repo: Option<String>` (the canonical `full_name`). The CLI `Reference:` line (printed from `ReferenceResolved`, which carries no repo) shows the **typed** value: `… (repo: <owner/repo>)`; the summary and JSON/napi `output.fromRepo` show the canonical one. | Same guarantees as `--repo`. | — |
| S15 | Run log: `log_line` appends ` approval any` / ` approval commit <sha7>` only when not `Deny` (existing lines unchanged); an approval granted at the prompt adds a line `build approved: commit <sha7>` (the request's line is written before the prompt). | The log shows what was approved. | Always appending (changes every line). |
| S13 | `--from-repo` conflicts with `--repo` and `--warm-cache`; napi `fromRepo` with `repoPath` (`InvalidArg`); `warmCache()` gets no `fromRepo`. | One source per build; untrusted builds are never cached. | — |
| S14 | F (persisted / user-managed trust) stays rejected. | S16 is a fixed rule tied to the registry; no trust state to store or tamper with. | — |
| S16 | **Owner trust (your decision, 2026-12-09).** Trusted = on `github.com` and owner == the registry repo's owner (`Project.owner`, `wp-media` today): exact login, ASCII case ignored (`wp-media-x`, other hosts, `www.github.com` don't match). One pure fn `trust::is_trusted_owner(owner, project)`. (a) **Registry fork PRs:** owner from the API's `head.repo.full_name`; trusted → no approval, credentials kept, cacheable and warmable (as a same-repo PR), but the checkout stays strict (pinned `refs/pull/N/head`); deleted head repo (`None`) stays untrusted. (b) **`--from-repo`:** S8; trusted → no prompt, credentials kept; still uncached (S9), pinned (S11), isolated (S12); a PR inside it whose head is another owner's stays gated by `ensure_fork_approved`. (c) **Local `--repo`:** `origin` and tracking remotes match on host + owner, any repo name, every form `parse_repo_url` accepts (`https://`, `ssh://`, scp-like `git@github.com:`, `git://`; `insteadOf` applied). A local branch tracking `refs/pull/N/*` stays untrusted (`PullRequestCheckout`): an org repo serves PR heads written in outside forks, and git alone can't tell. | Org code needs no prompt (your call). | Trusting only the registry repo (current); trusting PR refs of org repos. |

## 4. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Owner trust (S16) lets anyone who can push to any `wp-media` repo run code on the builder's machine without a prompt, incl. advisory collaborators (write on the temporary fork, possibly outside the org: A9) | Accepted (your decision). Bounded: exact owner on github.com only; the API's canonical owner for PRs and `--from-repo` (a repo transferred out of the org is untrusted at once); outside PR heads, deleted forks and local PR refs stay gated; pinned checkouts; `Reference:` and the run log name the repo. The local URL check stays a heuristic (redirects not followed), as before. |
| Untrusted npm/composer scripts run through a new path (B, C, D) | Core gate before clone/run for every path (`ensure_fork_approved`, `ensure_local_approved`, new `ensure_source_repo_approved`); approval bound to the full SHA; fail closed; credentials stripped; never cached. Tests per path assert nothing is cloned or run when refused. |
| Token sent to a repo that must not get it | C: github.com only (S7), git token only for API-confirmed private targets (S10); negative tests (public target → no token env on git; malformed input never reaches git). E dropped. |
| Approved branch/tag moves before checkout (C) | Pinned checkout + `verify_head` (S11). |
| Cache poisoning / mixed provenance | C and D never touch the cache (S9, D4); tests assert no row is written and none is read. |
| `-y` silently approving code | S3; test: `-y` without `--trust-fork` on a non-terminal still refuses with `not_approved`. |
| A prompt mid-install surprises users / holds locks | Prompt happens before `apply` (F3); declining changes nothing (`Aborted`-style message, exit 1, `not_approved`). |
| `--json` consumers see a changed code (`build_failed` → `not_approved`) | Release notes, `references/sites.md`, CLI README. |
| New public `Error` variants / struct fields break external matches or literals | Minor release 3.5.0, release notes list them (precedent 3.4.0). |
| Advisory details leaking into this public repo | No identifiers in docs/tests/commits; tests use fakes and `file://` remotes; P3.7's results are recorded as facts only. |
| GitHub advisory-fork behavior changes / unverified token types | Fail closed on any unexpected API answer; docs list what was verified (A7). |
| Regressions in registry builds (P3.2 refactor touches every build) | P3.2 is behavior-neutral and lands alone, with the existing suite green and new unit tests of the target mapping. |
| Intended test changes (`CLAUDE.md`: never edit a test to pass) | Listed per phase with the reason: P1.0 `origin_matches_only_the_registry_repository_on_github` (`git/local/trust.rs` ~811): the `wp-media/imagify-plugin` row flips to trusted and the test is renamed (behavior change S16), and `ForkInfo` literals gain `trusted_owner` (shape only); P1.1 `deploy/tests.rs` (~799–813) fork errors `build_failed` → `not_approved` (behavior change S4); P1.2 the `BuildArgs` literal in `cli/…/commands/build.rs` tests (~899) when fields move to a shared struct (shape only). Log-line asserts stay untouched (S15). |
| CLI/skill/README drift | Every phase that changes a surface updates `SKILL.md`, `references/git-refs.md`, `references/sites.md`, `crates/cli/README.md`, crate READMEs in the same change (`CLAUDE.md`). |

## 5. Stack

Rust 1.97+ / edition 2024 (workspace `3.4.0` → `3.5.0` in P4), tokio 1, clap 4, octocrab 0.54, napi 3.14.2 / napi-derive 3.6.12, system `git` (≥ 2.31 for token operations, checked by `git::auth`; no `--end-of-options`). **No new dependency.** napi `.d.ts`/`index.js` are CI-generated: never edit or commit them.

## 6. Phases

Effort: XS < 1 h · S ≈ half day · M ≈ 1 day · L ≈ 2–3 days. Every phase: run the validation suite from `CLAUDE.md` (+ `npm test` for napi phases) with throwaway `APVM_CACHE_DIR`/`APVM_INVENTORY`; update the docs it lists; edit an existing test only where the phase lists it, with the reason in the commit.

Order and dependencies (each phase header repeats its own):

| Phase | Depends | Parallel with |
|---|---|---|
| P1.0 | P0 | P1.1, P3.1, P3.2 |
| P1.1 | P0 | P1.0, P3.1, P3.2 |
| P1.2, P1.3, P2.1 | P1.1 | each other, P3.x |
| P2.2 | P1.2, P2.1 | P2.3 |
| P2.3 | P1.3, P2.1 | P2.2 |
| P3.1, P3.2 | P0 | each other, P1.x, P2.x |
| P3.3 | P1.1, P3.1 | P3.2, P2.x |
| P3.4 | P1.0, P3.2, P3.3 | P2.x |
| P3.5 | P1.2, P2.2, P3.4 | P3.6 |
| P3.6 | P1.3, P2.3, P3.4 | P3.5 |
| P3.7 | P3.5 | — |
| P4 | P1.0–P3.7 | — |

### P1 — Owner trust (P1.0) and B: fork approval for install builds

#### P1.0 — Core: owner trust (S16) · S · medium · Depends: P0 · Parallel: P1.1, P3.1, P3.2
- **Goal:** code from any `github.com/<registry owner>/*` repo builds without approval on every existing path (`apvm build`, napi `build`/`warmCache`, `--repo`).
- **How:**
  - `trust::is_trusted_owner(owner: &str, project: &Project) -> bool` (pure; empty → false) and `owner_of(full_name) -> Option<&str>` (exactly one `/`, both parts non-empty; else `None` → untrusted).
  - `ForkInfo` gains `pub trusted_owner: bool` (`false` from `from_pull_request`). `BuildCommand::execute` sets it right after resolving, before `refuse_fork_warm` and `ensure_fork_approved` (one helper, `mark_trusted_owner(&mut ResolvedRef, &Project)`). `ensure_fork_approved`, `strips_credentials`, `is_cacheable`, `refuse_fork_warm`: a fork with `trusted_owner` counts as no fork. `checkout_resolved`'s `is_fork` (strict PR checkout) is unchanged. The CLI `Reference:` line keeps `(fork: …)`.
  - Local: `origin_matches` → `owner_matches` (host + owner); `is_registry_url` → `is_trusted_url`; module-doc table; `UntrustedReason` and CLI `approval/local.rs` texts say "not a repository of <owner> on github.com" instead of "not a clone of <owner/repo>". `PullRequestCheckout` unchanged.
- **Edge cases:** head owner case differs (`WP-Media`) → trusted; `wp-media-x/…`, `wp-mediax`, deleted fork → untrusted; local origin `git@github.com:wp-media/other.git`, `ssh://…`, `git://…`, `insteadOf`-rewritten → trusted; `www.github.com`/GHE → untrusted; trusted origin + branch tracking `refs/pull/N/head` → untrusted.
- **Intended test changes:** see §4 (P1.0).
- **Tests:** `is_trusted_owner`/`owner_of` tables; gate, `strips_credentials`, `is_cacheable`, `refuse_fork_warm` with trusted/untrusted forks; `mark_trusted_owner`; a hermetic build of a same-owner fork PR with `Deny` builds, keeps credential vars and stores a cache row, while another owner's is refused before clone; local trust e2e (`tests/local_build_e2e.rs` helpers): another org repo as origin/tracking → trusted, PR-ref tracking → untrusted.
- **Docs:** `crates/core/README.md`, `SKILL.md` + `references/git-refs.md` (fork and local-trust sections), `crates/cli/README.md`, `crates/napi/README.md` (trust wording).


#### P1.1 — Core: approval on `BuildPackageRequest`, `not_approved` code · S · easy · Depends: P0 · Parallel: P3.1, P3.2
- **Done (2026-12-09):** `BuildPackageRequest.fork_approval` (default `Deny`) + setter, passed on by `build_request`; `log_line` appends ` approval any` / ` approval commit <sha7>` only when not `Deny` (a non-SHA value is `log_quoted`, cut at 64 chars + `…`). `deploy::NOT_APPROVED`; `error_code`: fork/local approval errors → `not_approved`, `LocalRepo` → `invalid_input`. Note: `not_approved` is a core const beside `BUILD_FAILED`, **not** an `apvm_sites::Code` variant (that enum holds no deploy-level codes such as `build_failed`/`confirmation_required`), so `codes_are_stable_strings` is unchanged. The CLI (`core_code`) and napi's `installBuild` run log go through `error_code`, so both already report `not_approved` for an unapproved fork PR; napi's `a_fork_pr_rejects_with_its_code_and_details` (missed in §4) now expects `failed: not_approved:`; docs that said `build_failed` for it were updated (SKILL.md, `git-refs.md`, `sites.md`, CLI README, core README). P1.2/P1.3 still rewrite the "can't approve" texts.

#### P1.2 — CLI: `wp install --trust-fork` and the prompt · M · medium · Depends: P1.1 · Parallel: P1.3, P2.1
- **Goal:** `apvm wp install -s x wp-rocket pr:9172` asks `[y/N]` when the build starts (terminal), else refuses naming `--trust-fork`; `--trust-fork` builds without asking.
- **How:**
  - New shared `#[derive(Args)] OriginArgs { trust_fork }` in `cli/src/commands/build.rs`, flattened into `BuildArgs` and `wp install`'s args (P2.2 and P3.5 add fields). No `conflicts_with` naming `warm_cache` inside it: put conflicts on `--warm-cache` (`conflicts_with_all = ["no_cache", "repo"]`). `apvm build --help` text unchanged.
  - In `wp install`, `--trust-fork` requires a build source (`mut_arg`/`requires = "plugin"` on the flattened `SourceArgs`, or a usage check in `check_request` → `invalid_input`).
  - Make `mod approval` `pub(crate)`. In the **CLI** `ApvmPackager` (`cli/…/wp/install/build.rs`, not core's), extract `async fn build_approved(trust, registry, ask, build: impl FnMut(ForkApproval, bool) -> Fut)` that runs `run_approved` and creates one spinner per attempt (dropped, so cleared, before `next_step` asks); the retry doesn't reprint the header. When the approval was granted by the prompt, log `build approved: commit <sha7>` (S15).
  - `BuildFailure::NotApproved(msg)` → new `Failure::NotApproved(String)`, code `not_approved`, exit 1; `BuildFailure::Core(e)` → `Failure::Core(e)`.
  - `-y` never approves (S3); `--dry-run` builds nothing so asks nothing. Production `Ask` = `ask_if_visible(stderr.is_terminal(), …)`.
- **Edge cases:** `--json` → question on stderr, stdout stays JSON; non-terminal stdin or stderr → refuse, never block; stale approval → `not_approved`, not re-asked; same-repo PR / release → no prompt; no site runs a step → nothing built or asked.
- **Intended test change:** the `BuildArgs` literal in `commands/build.rs` tests (~899) gains `origin: OriginArgs { .. }` (shape only).
- **Tests:** `build_approved` with an injected build closure and `Ask`: yes → second call gets `Commit(sha)`; no/empty/EOF → `not_approved`; not askable → message names `--trust-fork`; `trust = true` → first call `Any`, never asks; stale → `not_approved`, one ask at most. Clap: `--trust-fork` without `<PLUGIN>` refused; `apvm build --trust-fork --warm-cache` still accepted. `Failure::NotApproved` code and JSON shape.
- **Docs:** `SKILL.md` (flag, prompt, troubleshooting row), `references/sites.md`, `references/git-refs.md` (fork section and workarounds), `crates/cli/README.md` (drop "`apvm wp install` can't approve").
- **Done:** suite green; manual on a test site: fork PR asks, **n** changes nothing; no TTY refuses; `--trust-fork` builds the PR head.

#### P1.3 — napi: `installBuild` approval · S · easy · Depends: P1.1 · Parallel: P1.2, P2.1
- **How:** `JsInstallBuildOptions` `approvedForkCommit?`, `trustFork?`; both in `BUILD_KEYS`; `BuildFields` → `types::fork_approval` (both → `InvalidArg`). Rejections keep `ForkNotApproved`/`ForkApprovalStale` codes and props; add a retry hint naming `installBuild`'s options (as `build()`'s `retry_hint`, `napi/src/apvm.rs`); fix `core()`'s doc ("no option here approves").
- **Tests:** `read_install_build` (each option, both → error, `null` = absent); Node offline: both → `InvalidArg`.
- **Docs:** `crates/napi/README.md` (the "take no approval" sentences at ~131, ~421, ~434; `buildFromPr()` still none, S5).

### P2 — D: local clones for install builds

#### P2.1 — Core: `BuildPackageRequest.local` · S · easy · Depends: P1.1 · Parallel: P1.2, P1.3
- **How:** `pub local: Option<LocalSource>` + setter, passed by `build_request`; `log_line` appends ` local '<root>'[ +uncommitted]` only when set (quoted, escaped).
- **Tests:** unit (passes through; log line); a `build_package` test on a scratch repo (helpers of `tests/local_build_e2e.rs`): artifacts bound, no cache row; untrusted repo, `Deny` → `LocalRepoNotTrusted` (`not_approved`).
- **Docs:** `crates/core/README.md`.

#### P2.2 — CLI: `wp install --repo/--uncommitted` · S · easy · Depends: P1.2, P2.1 · Parallel: P2.3
- **How:** move `repo`/`uncommitted` into `OriginArgs` (`--uncommitted` `requires = "repo"`; `--warm-cache` conflicts with `repo`, set in P1.2). In `wp install`, `--repo` requires a build source. `execute` builds the packager before `prepare`: open the repo (`LocalRepo::open`, absolute root) **once** before the packager is created and pass the `LocalSource` into both the request and the log line, so no site is probed on a bad path (`invalid_input`). `Source` line: `Source   <plugin> · <ref> (local: <root>[, + uncommitted changes]; built after confirmation; not cached)`. `--no-cache` accepted, redundant.
- **Edge cases:** relative path → CWD; `--uncommitted` on a ref ≠ HEAD → core `Error::LocalRepo` (`not_head`) → `invalid_input`; `--dry-run` opens the repo, builds nothing; untrusted clone → P1.2's prompt (`LocalRepoNotTrusted`).
- **Tests:** clap; `source_text` variants; a non-repo dir refused before the (fake) engine is called; `build_approved` with a `LocalRepoNotTrusted` refusal.
- **Docs:** `SKILL.md`, `references/sites.md`, `references/git-refs.md` (workarounds now `wp install --repo`), `crates/cli/README.md`.

#### P2.3 — napi: `installBuild` `repoPath`/`includeUncommitted` · S · easy · Depends: P1.3, P2.1 · Parallel: P2.2
- **How:** both in `BUILD_KEYS`; reuse `types`' local-source helper (absolute, `includeUncommitted` needs `repoPath`). The repo is opened at build time (S6).
- **Tests:** option reading; Node offline: relative path / `includeUncommitted` alone → `InvalidArg`.
- **Docs:** `crates/napi/README.md`.

### P3 — C: other GitHub repositories

#### P3.1 — Core: `GitHubRepo` input and repository metadata · S · easy · Depends: P0 · Parallel: P1.x, P2.x, P3.2
- **Done (2026-12-09):** `apvm_core::git::{GitHubRepo, InvalidGitHubRepo}` (pub: P3.5's clap `value_parser`, P3.6; private fields, `owner()`/`repo()`/`full_name()`/`eq_ignore_case`/`Display`); `GitHubClient::get_repository(&GitHubRepo) -> Result<Option<RepoMeta>>` and `apvm_core::github::RepoMeta` (pub like the client's other methods, `#[non_exhaustive]`); test-only `github::fake::client_routes(&[(target, status, json)])`. Notes for later phases:
  - Takes `&GitHubRepo`, not two strings: only validated names reach the URL.
  - An unexpected answer (missing field, `full_name` refused by `parse`, `default_branch` not a valid branch name per `git::is_ref_name`, now `pub(crate)`) is `Error::Git`; P3.3 maps `InvalidGitHubRepo` with its `to_string()` (input already cut and escaped).
  - Fixed on the way (verified): octocrab displays an HTTP error only as `GitHub`, so `Error::GitHub` lost GitHub's message (S10); it now reads `GitHub API error: <status>: <message>` (escaped) for every caller.
  - octocrab follows redirects, so a renamed/transferred repo answers with its new `full_name` (S8 decides trust from it).

#### P3.2 — Core: build target refactor (no behavior change) · M · medium · Depends: P0 · Parallel: P3.1, P1.x, P2.x
- **Done (2026-12-09):** `commands/build_target.rs`: `pub(crate) BuildTarget { owner, repo, repo_url, default_branch, is_private, has_releases, other_repo: Option<OtherRepo { full_name: String, trusted }> }`, `BuildTarget::registry(&Project)`, methods `git_token(token)` (replaces the free `git_token(&Project, …)`) and `ensure_token(token)` (`PrivateRepoNoToken`). `execute` makes the target once after the local early return and passes it (with `&Project` for name/builder) to `resolve_reference`, `build_resolved_on`, `try_cache_fast_path_on`, `detect_version_pre_clone_on`, `fetch_and_detect_version`, `run_clone_build`, `download_release`; `try_early_resolve_github_ref` keeps its `(owner, repo, has_releases)` params, fed from the target. `BuildWorkspace::new` kept. No `project_info.(owner|repo|repo_url|default_branch|is_private|has_releases)` left in `build.rs`.
- **Notes for P3.4:** the `_on` names exist because the old project-only names (`build_resolved`, `try_cache_fast_path`, `detect_version_pre_clone`, `git_token`) are kept as registry-target adapters in `build.rs`'s test module, so no existing test was edited; new tests call the `_on` methods with a target (as `a_build_clones_and_checks_out_the_target_not_the_project_repo` does: a target `file://` origin with its own default branch; reading the clone URL, clone message or default branch from the project fails it). `OtherRepo.full_name` is a `String`; switch to `git::GitHubRepo` (P3.1) if useful. `other_repo` is always `None` so far.

#### P3.3 — Core: source-repo errors and gate (pure) · S · easy · Depends: P1.1, P3.1
- **Done (2026-12-09):** `Error::{SourceRepoNotFound { repo }, InvalidSourceRepo(String), SourceRepoNotTrusted { repo, reference, commit: Option }, SourceRepoApprovalStale { repo, approved, current: Option }}`; `error_code`: first two → `invalid_input`, last two → `not_approved`. `impl From<InvalidGitHubRepo> for Error` (→ `InvalidSourceRepo(to_string())`). `trust::ensure_source_repo_approved(&OtherRepo, &ResolvedRef, &ForkApproval)` (pub(crate), `#[cfg_attr(not(test), expect(dead_code))]` until P3.4 calls it: remove the attribute then). napi: all four `InvalidArg`; codes `SourceRepoNotTrusted`/`SourceRepoApprovalStale` (others `InvalidArg`); props `repo`+`commit` / `repo`+`approved`+`current`; `retry_hint` names `build()`'s options. Notes for later phases:
  - `reference` = `resolved.input` (as typed, shown with `shown_ref`); not a napi prop (plan list). Messages cut+escape repo (140 chars: the longest valid name), reference, commits. `NotTrusted` ends `Approve commit <sha> to build it` / `Its commit is unknown: only an approval of any commit builds it`. `InvalidSourceRepo`'s text is a whole message (P3.4 writes full sentences; shown via `printable`).
  - `OtherRepo.full_name` stays a `String` (the gate and errors need only text; P3.4 fills it from the API's canonical name, already validated by `GitHubRepo::parse`).
  - CLI: no exhaustive match on `Error` needed arms; `next_step`'s catch-all reports both source-repo refusals as `BuildFailure::Core` (never asks, never retries; tests lock it) until P3.5 adds `Untrusted::SourceRepo`.

#### P3.4 — Core: `from_repo` pipeline · L · hard · Depends: P3.2, P3.3
- **Goal:** `BuildRequest::from_repo(Some(GitHubRepo))` and `BuildPackageRequest::from_repo(..)` (passed by `build_request`, logged as ` repo '<owner/repo>'` when set) build from that repo under S8–S13.
- **How, in `execute`, before any clone:**
  1. With `local` → `InvalidSourceRepo`; `warm_cache` → `Error::Cache` (as local warm).
  2. `get_repository` → `None` → `SourceRepoNotFound`; canonical name equal to the registry's (ignore case) → `InvalidSourceRepo` ("drop --from-repo"). `BuildTarget::from_repo(meta, project)`: url `https://github.com/<full_name>.git`, `default_branch` from meta, `is_private` from meta, `has_releases = false`, `other_repo = Some(OtherRepo { full_name, trusted: is_trusted_owner(<canonical owner>, project) })`. `PrivateRepoNoToken` checked on this target (not the registry's).
  3. `release:` prefix / release keywords → `InvalidSourceRepo` before resolving.
  4. Resolve against the target; report `ReferenceResolved`; `mark_trusted_owner` (P1.0); `ensure_source_repo_approved` (passes when trusted), then `ensure_fork_approved`. Nothing cloned or run before.
  5. **Cache:** when `other_repo` is set (trusted or not), skip `try_cache_fast_path` entirely and compute `cacheable = trust::is_cacheable(&resolved) && target.other_repo.is_none()` in `run_clone_build` (this gates both partial reuse and the store; `caching_enabled` alone does not gate the store).
  6. Clone: `BuildWorkspace::with_repo_name(project.name, url, project.repo, token-if-private)` + `restrict_to_owner`; `strip_credentials = strips_credentials(&resolved) || target.other_repo.as_ref().is_some_and(|o| !o.trusted)`.
  7. **Pinned checkout for every ref:** branch/tag → `checkout_detached(resolved sha)` + `verify_head`; PR → `checkout_pull_request` with the strict path when `is_fork || other_repo.is_some()` (missing approved head → error, never the moved tip); unknown `commit_sha` → error.
  8. Identity check: move `ensure_identity` to `checked_out.rs`, taking an error constructor (local: `Error::LocalRepo` as today; target: `InvalidSourceRepo("<repo> is not a <project> repository: … missing at <sha7>")`).
  9. `BuildOutput.from_repo = Some(full_name)`; `description()` adds `(repo: <full_name>)`.
- **Test seam:** `BuildTarget` url override for tests (`file://` remote) + `client_routes` for API answers.
- **Tests (hermetic):** refused before clone (no workspace dir, no git spawned); public target → git env without auth entries; private → with them; branch moved after resolve → error; same-repo PR in the target force-pushed after approval → error, nothing built; `release:` refused; same-as-registry refused; target with default branch `main` builds; identity mismatch refused; no cache row written and a pre-seeded row at that commit not served; target PR from another fork passes both gates with one `Commit(sha)`; registry private project + public target without token builds; same-owner target with `Deny` builds without asking, credentials kept, still no cache row; typed `wp-media/x` whose API `full_name` has another owner (transferred) → untrusted; `log_line` with `from_repo`.
- **Docs:** `crates/core/README.md`.

#### P3.5 — CLI: `--from-repo` on `build` and `wp install` · M · medium · Depends: P1.2, P2.2, P3.4 · Parallel: P3.6
- **How:** `--from-repo <OWNER/REPO>` in `OriginArgs` (`value_parser` = `GitHubRepo::parse`; `conflicts_with = "repo"`; add `from_repo` to `--warm-cache`'s `conflicts_with_all`). `wp install`: requires a build source; refuse `release:`/release keywords in `prepare` (before sites). `approval.rs`: `Untrusted::SourceRepo` + prompt ("⚠ This build uses code from <repo>, not from <registry>. Building it runs that code's npm/composer scripts on this machine, with your permissions … Commit: <sha7> Build it? [y/N]"), declined/non-interactive messages naming `--trust-fork`; `next_step` arms (a trusted target never refuses, so never asks): `SourceRepoApprovalStale` → `NotApproved`; `SourceRepoNotTrusted { commit: None }` → not asked (like `unknown_commit_message`); never asks under `Any`. `Reference: … (repo: <typed>)`, summary `Source: not cached (other repository)`, install `Source` line `(repo: <owner/repo>; built after confirmation; not cached)`, JSON `fromRepo`.
- **Tests:** clap (conflicts, invalid values, `wp install --from-repo` without plugin); prompt text escaped; `next_step` arms; `build_approved` with a source-repo refusal; release refused before sites.
- **Docs:** `SKILL.md`, `references/git-refs.md` ("Other GitHub repositories": advisory forks need a token that can read them — verified with a `gh` OAuth token; they vanish when the advisory is published), `references/sites.md`, `crates/cli/README.md`, root `README.md`.

#### P3.6 — napi: `fromRepo` · S · easy · Depends: P1.3, P2.3, P3.4 · Parallel: P3.5
- **How:** `BuildOptions.fromRepo`, `installBuild` `fromRepo` (`BUILD_KEYS`; parsed with `GitHubRepo::parse`; `release:` refused in the reader); with `repoPath` → `InvalidArg`; `JsBuildOutput.fromRepo`.
- **Tests:** option reading and conflicts; Node offline: invalid `fromRepo`, `fromRepo` + `repoPath` → `InvalidArg`.
- **Docs:** `crates/napi/README.md`.

#### P3.7 — Manual acceptance (advisory fork) · XS · easy · Depends: P3.5
- Isolated `HOME`/`APVM_CACHE_DIR`/`APVM_INVENTORY`; a token that can read an advisory fork: `apvm build <plugin> pr:<n> <tmp> --from-repo <advisory fork>` builds the PR head **without asking** (S16); a fork branch builds; another owner's public fork asks, **n** builds nothing, **y** builds; no token → `SourceRepoNotFound`; a public fork builds and `GIT_TRACE_CURL=1` shows no `Authorization:` header (git redacts values; delete the trace after checking); cache dir has no row. Record results here as facts, no identifiers; try classic and fine-grained PATs if available (A7).

### P4 — Release 3.5.0 · XS · easy · Depends: P1.1–P3.7
- Version bump per the established checklist (Cargo.toml, Cargo.lock, package.json, package-lock.json, `SKILL.md` version line). Hand-written notes: owner trust (S16: what is trusted now, what stays gated), install approvals (`--trust-fork`, napi options), `not_approved` (was `build_failed`), `LocalRepo` → `invalid_input`, `wp install --repo`, `--from-repo`/`fromRepo` (what's verified for advisory forks), new public fields and `Error` variants. Tag/release only when you say so.

## 7. Out of scope / later

- **E** non-GitHub remotes (S1). Workaround: clone, then `--repo` (+ `--trust-fork`).
- GitHub Enterprise hosts; releases from other repos; caching untrusted builds; `buildFromPr()` approval (S5); persisted trust (F, S14).

## 8. Audit log (2026-12-08)

Adversarial audit of this plan; every finding re-checked against the code before fixing. Fixed: same-repo PRs inside a `--from-repo` target fell back to a moved tip after approval (now strict for every untrusted target, S11, P3.4.7); the store is gated on `is_cacheable`, not `caching_enabled`, so the cache bypass is spelled out (P3.4.5); `default_branch` added to the target (F10, P3.1); `from_repo` on `BuildPackageRequest` (P3.4); dangling `warm_cache` clap ids in a shared struct (P1.2, P3.5); dependency edges (P2.2/P2.3 → P3.5/P3.6); P1.2 tests now reach the approval code (`build_approved`); intended test edits listed (§4); log line only when approved (S15); old P3.3 split into P3.3/P3.4; `--uncommitted` ≠ HEAD is `Error::LocalRepo`; 401/403 not "not found"; optional octocrab `full_name`; missing error arms (`next_step`, napi `core_error_code`, `retry_hint`); `Reference:` source; target-side token check; `GIT_TRACE` → `GIT_TRACE_CURL`; docs lists; registry builds keep `BuildWorkspace::new`; early `release:` refusal; D1 revisited (S1); napi opens `repoPath` late (S6); UTC date; F2 chains; parse edge cases; identity error per source. Checked correct: F1–F15, octocrab 0.54.3 `private: Option<bool>`, peeled tag SHAs from `ls-remote`, `BuildPackageRequest` is `#[non_exhaustive]`, token never written to `.git/config`, A1–A8 consistent with the code.

Revision 2026-12-09 (your decisions): S16 owner trust (new P1.0; S8, S12, S14, P3.2–P3.4, P3.5, P3.7, P4, §4 updated; A9 from GitHub docs). Not re-audited.

