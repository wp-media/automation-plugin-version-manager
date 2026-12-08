# Build sources: fork approval for installs, other repos, local clones, other remotes

Status: **draft — only P0 defined** (2026-12-08). P0 investigates and writes P1… into this file. Follows [fork-and-local-builds](fork-and-local-builds.md) (on `develop`, 3.4.0 unreleased): C–E come from its [§7 out-of-scope list](fork-and-local-builds.md#7-out-of-scope--later); B from the documented limit "`apvm wp install` can't approve" (`crates/cli/README.md`).

## TL;DR

- Four follow-ups to the fork-PR and `--repo` builds: **B** approve fork PRs in `apvm wp install` / napi `installBuild`; **C** build a registered plugin from another GitHub repo (incl. GitHub Security Advisory temporary private forks); **D** `--repo <DIR>` for `wp install` / `installBuild`; **E** builds from non-GitHub remotes.
- Each can run code not from the registry repo; such code must go through the existing trust gate, credential stripping and no-cache rules (a `--repo` clone of the registry repo stays trusted, D10). C and E are security-sensitive.
- This plan defines only **P0**: verify the facts below, answer the open questions, run a manual check against a real advisory fork, and write small implementation phases with a go/no-go per item (D or E may be dropped).
- Workarounds today: fork PR: `apvm build … --trust-fork`, then `apvm wp install --zip`. Other repos, advisory forks, other hosts: clone, `apvm build … --repo <DIR>` (+ `--trust-fork`), then `--zip` (see [git-refs](../../.claude/skills/apvm-cli/references/git-refs.md)).

## 1. Context and goal

`develop` (3.4.0, unreleased) has fork-PR builds (gated, D11: no stored approvals) and local-clone builds (`--repo`) in `apvm build` and napi `build`, not in the site-deployment install path, and builds still come only from each project's fixed GitHub repo. Goal: let users install what they build (B, D) and build from repos other than the registry one (C, E) without weakening the trust model.

## 2. Items (starting hypotheses; P0 verifies)

| Item | Problem / current behavior | Rough effort |
|---|---|---|
| **B** — fork approval for install builds | `wp install <PLUGIN> <REF>` and napi `installBuild` have no `--trust-fork`/`approvedForkCommit`. `build_request` (`crates/core/src/deploy.rs`) leaves `ForkApproval::Deny`, so a fork PR fails with `ForkNotApproved`, reported as `build_failed` (`error_code`, same file: "no approval option yet"). | S · low-medium |
| **C** — other GitHub repo (`--from-repo <OWNER/REPO>`, napi `fromRepo`) | The repo is fixed per project (`Project.owner`/`repo`, `crates/core/src/projects/registry.rs`); `Project` is not `Clone` (`builder: Box<dyn Builder>`). Git sends the token only when `project.is_private` (`git_token`, `crates/core/src/commands/build.rs`), which would be wrong for a repo of different privacy. Open: release refs, a trust gate covering same-owner forks (they may have outside collaborators), never caching, clone dir naming. | M–L · medium-high |
| **D** — `--repo <DIR>` for install builds | Local builds exist for `apvm build` (`crates/core/src/commands/local_build.rs`, trust check in `commands/trust.rs`) but not in `wp install` (`crates/cli/src/commands/wp/install/build.rs`) or napi `installBuild` (`crates/napi/src/sites_install_build.rs`). | M · medium |
| **E** — non-GitHub remotes (GitLab, plain git URL) | Branches/tags already resolve without the API (`git ls-remote` + tags probe: `RemoteGit`, `crates/core/src/git/remote.rs`; `RefResolver.remote`, `git/resolver.rs`); PRs, commit checks, releases and builder file reads use the GitHub API (`crates/core/src/github/`, API root hardcoded to `api.github.com`). `git::auth` scopes the token header to whatever `https` host the URL names (`https_scope`, `git/auth.rs`): no GitHub check or host allowlist exists. Needs a trust model and a credentials story. Overlaps with D (clone anywhere, then `--repo`). | L–XL · high |
| **F** — persisted trust / auto-trust same-owner repos | **Rejected**: conflicts with D11 ([fork-and-local-builds](fork-and-local-builds.md) §2, §7). P0 must not reopen it without new evidence and a written threat analysis. | — |

## 3. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Untrusted npm/composer scripts run on the user's machine through a new source | Every non-registry source goes through the existing gate (`ForkApproval`: per-commit, or the explicit any-commit opt-in `Any` that `--trust-fork`/`trustFork` set; fail closed), `CREDENTIAL_ENV_VARS` stripping and no caching; P0 lists, per item, where each check runs. |
| Token sent to a repo or host that must not get it | Today `git::auth` sends it to any `https` host the URL names; P0 designs a host allowlist for C/E plus token-by-target-privacy, each with negative tests. |
| Cache poisoning / mixed provenance | Non-registry builds never write the cache (`trust::is_cacheable`); an approved fork PR may still be served a registry-built entry at the same commit (fast path after the gate, `commands/build.rs`). P0 decides the read policy for C/E and confirms cache keys can't collide. |
| Regressions in registry builds and installs | New behavior is opt-in; default paths unchanged; each phase keeps existing tests green and adds regression tests. |
| Confirmation `-y` silently approving code | Code trust only via the prompt or `--trust-fork`, never implied by `wp install -y`; P0 confirms. |
| Advisory details leaking into this public repo | No advisory ids, private repo names or hosts in docs, tests or commits; tests use fakes and `file://` remotes (E refuses `file://`, so its e2e tests need a test seam or a local git server). |
| GitHub advisory-fork behavior unverified or changing | P0 manual check; fail closed on anything unexpected. |
| CLI/skill/README drift | `CLAUDE.md` "APVM CLI Skill Maintenance" updates in the same phase as each surface change. |
| Overlap with pending 3.4.0 release work | Branch from current `develop`; small independent phases. |

## 4. Stack

Rust 1.97 / edition 2024 (workspace `3.4.0`), tokio 1, clap 4, octocrab 0.54, napi 3.14.2 / napi-derive 3.6.12, system `git` (no minimum for public/local builds; ≥ 2.31 for token-authenticated ops, checked by `git::auth`). apvm avoids `--end-of-options` (git 2.30) on purpose, so E's refusal of option-like URLs must not rely on it. No new dependency expected; P0 justifies any it proposes (latest stable, safe).

## 5. Phases

Effort: XS < 1 h · S ≈ half day · M ≈ 1 day · L ≈ 2–3 days · XL > 3 days.

### P0 — Investigate and plan · M · medium-high · Depends: — · Parallel: —

**Goal:** verified facts, decisions and implementation phases for B–E, ready for user review.

**Read first:** [fork-and-local-builds](fork-and-local-builds.md) §3.1 (fork gate), §4.1 (local trust check, D10), §2 (D11), §6; under `crates/core/src/`: `commands/{build,trust,local_build,checked_out}.rs`, `deploy.rs`, `git/{auth,workspace,repository,remote,resolver}.rs`, `github/client.rs`, `projects/registry.rs`; under `crates/cli/src/commands/`: `build/approval.rs`, `wp/install.rs`, `wp/install/build.rs`; under `crates/napi/src/`: `{sites_install_build,types,error}.rs`.

**Running apvm** (hermetic tests, manual advisory-fork check): throwaway `APVM_CACHE_DIR` and `APVM_INVENTORY` on each command (`CLAUDE.md`); no tokens in recorded output.

**Tasks**

1. **B**
   - Confirm the failure path with a hermetic test or fake: fork PR → `ForkNotApproved` → `build_failed`.
   - Install takes at most one build (`build: Option<SourceArgs>`, `wp/install.rs`; napi one `project`/`gitRef`): no per-source design.
   - The plan resolves nothing and shows no commit (`Source … (built after confirmation; …)`, `source_text` in `wp/install/build.rs`); fork status and commit are known only at build time. Decide: resolve the PR before the plan (API lookup) vs. prompt mid-run after confirmation; what `--dry-run`, `--json` and non-TTY show.
   - Decide: `--trust-fork` semantics (whether installs may use `ForkApproval::Any` or only a commit approval); whether `-y` may ever imply code trust (default no); napi `trustFork`/`approvedForkCommit` on `installBuild` and its error code (keep `build_failed` or a dedicated code).
   - Confirm credential stripping already applies on the deploy path.
   - napi `buildFromPr()` takes no approval either (`crates/napi/README.md`): in or out of B's scope.
2. **C**
   - How to override repo per build without `Clone` on `Project` (e.g. a repo override on `BuildRequest`); every place that reads `owner`/`repo`/`repo_url`/`is_private`.
   - Token scoping: privacy of the target repo from the API (fail closed if unknown); never send the token to a public target via git; decide whether the API client may use it for the target.
   - Input: accepted `OWNER/REPO` syntax (GitHub's allowed characters, case), whether URLs are accepted, host allowlist: github.com only (GitHub Enterprise out of scope; there is no host setting), with a negative test.
   - Refs: `pr:` numbers belong to the target repo; `branch:`/`tag:`/`commit:` resolution; `release:` allowed or refused.
   - Trust: any non-registry repo is untrusted, same-owner forks included; reuse `ForkNotApproved` or add an error; prompt text naming the repo and commit.
   - Isolation: never cached; clone dir keeps the registry repo name (V11 in fork-and-local-builds); `identity_files` check after checkout; `Reference:`/summary/JSON shape.
   - **Manual advisory-fork check** (record results as facts, no identifiers): repo metadata via API (`private`, `fork`, parent); PR lookup on the fork; `refs/pull/N/head` served by the fork; token types that can read it (classic vs fine-grained); behavior after the advisory is published or closed. If no advisory fork is available, mark C blocked and say what is unverified.
3. **D**
   - Reuse `LocalSource` / `local_build.rs` and the §4.1 trust check; `--uncommitted` support; plan `Source` line and JSON; napi `repoPath`/`includeUncommitted` on `installBuild`; no cache, private build dir.
4. **E**
   - Reuse `RemoteGit` for branches/tags; PRs, commit checks, releases and builder file reads need the GitHub API: replace (e.g. fetch-and-verify for commits), refuse, or skip each; PR/MR refs (e.g. GitLab merge-request refs) in or out.
   - Host allowlist or explicit per-run host approval, so the token never reaches a non-GitHub host (negative test).
   - URL safety: allowed schemes (https, ssh), refuse `file://`, `ext::`, option-like values; git `protocol.allow` settings.
   - Credentials: none sent by apvm vs. relying on the user's git credential helpers / SSH agent; consequences for credential stripping.
   - Value vs. D (clone anywhere + `--repo`): recommend go, defer or drop.
5. **Cross-cutting**
   - Security review of each item: token scoping, trust gates, cache isolation, host allowlist, argument/shell injection, Windows paths.
   - Error mapping: new errors in napi `core_error_status` (exhaustive) and in `deploy::error_code`, whose `_ => build_failed` fallback would hide them (today the existing `LocalRepo` falls back to `build_failed` though user-fixable, napi `InvalidArg`: should map to `invalid_input`; `LocalRepoNotTrusted` needs a decision too).
   - napi: new `installBuild` options must join `BUILD_KEYS` (`sites_install_build.rs`), or they are rejected; `.d.ts`/`index.js` are CI-generated, never edited.
   - Docs and skill per `CLAUDE.md` "APVM CLI Skill Maintenance": `.claude/skills/apvm-cli/SKILL.md`, `references/git-refs.md`, `references/sites.md`, `crates/cli/README.md`, `crates/core/README.md`, `crates/napi/README.md`, root `README.md`; release notes; public API/semver impact (new `BuildRequest`/napi fields, errors) and target version (precedent: fork-and-local-builds P3).

**Deliverable:** this file extended with: verified facts (with file refs or command results, no secrets/identifiers); decisions for user acceptance; go/no-go per item; phases P1… (sub-phases allowed), each small and independently implementable and reviewable, with goal, definition of done, depends (`P0`, `P1-P2`), parallel-with, effort + difficulty, implementer instructions incl. edge cases, tests (unit, integration, e2e), docs; updated TL;DR, risks and status.

**Done:** every task above answered with evidence or explicitly marked unverified; advisory-fork check recorded (or C marked blocked); phases meet the rules above; user has reviewed and accepted the decisions.
