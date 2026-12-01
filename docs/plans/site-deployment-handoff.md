# Site deployment — handoff (state and how to continue)

Companion to [site-deployment.md](site-deployment.md) (the spec). Written 2026-12-01 for a fresh manager agent on a new Linux machine with no agent memory: this file replaces that memory.

**Lifetime:** update this file whenever the state changes (a phase merges, a finding opens or closes). Delete it, and the plan's link to it, in P12 (the last phase), or as soon as the plan is fully implemented.

## TL;DR

- At writing: 49 of 52 phases are merged into `feat/site-deployment` and pushed (tip `cd7e867`, the P10.2 merge). Left: P8.7 (implemented, audited, on its own pushed branch), P11 (docs + release 3.4.0), P12 (remove the temporary CI trigger).
- 3.4.0 also ships **fork-and-local-builds** (a separate plan on `develop`, approved, not implemented). The 3.4.0 release waits for it; the user decides the order (§2c).
- Merging `feat/site-deployment` into `develop` is the user's call (§2d). Until then every phase merges into `feat/site-deployment`, never `develop`.
- Process: one worker per phase in its own worktree → fresh adversarial audit → verify findings → fix → fresh recheck → merge `--no-ff` → push → watch CI. The manager only orchestrates.
- Current rule: no full local gates; push with `--no-verify`; GitHub CI is the gate (ask the user whether it still applies on the VM; §4).
- Project rules: [CLAUDE.md](../../CLAUDE.md). Don't repeat them here; workers must read them.

## 1. State (at writing, 2026-12-01; re-check with `git log` and `gh run list`)

| Item | State |
|---|---|
| Base | `feat/site-deployment` @ `cd7e867` (or later). Its CI (run 46708712790) was still running at writing: check `gh run list --branch feat/site-deployment` / `gh run view 46708712790`. The previous tip `d5d11b2` was fully green (run 46704093478). |
| Merged | P0–P8.6, P9.x, P10.x, P13.x (every phase except P8.7, P11, P12). |
| P8.7 | Branch `feat/sd-p8.7-napi-install-build` @ `c379abc`, pushed. Based on `eea9b91`; not yet reconciled with the base. Audit: no High/Medium. |
| `develop` | 4 commits ahead of the base at writing (`origin/develop` @ `5f72f54`), incl. the fork-and-local-builds plan (`8e08250`). |
| Generated files | Never commit `*.node`, `index.js`, `index.d.ts` (tracked, built by CI). |

## 2. Remaining work, in order

### a. P8.7 — napi `apvm.installBuild`
1. Merge the base (`cd7e867` or later) into the branch. Verified with `git merge-tree`: conflicts only in `crates/napi/src/sites_install.rs` (module doc) and `crates/napi/README.md`; keep both sides. The branch also rewrites the plan's P8.7 section (marks it ✅); keep the branch's version.
2. Fix the audit findings:
   - **L1:** docs name `network_switch` next to `network_restore` (`apvm.rs` JSDoc, `sites_install_build.rs`, napi README, plan), including that `installBuild` gates a bind-added `network_switch` that `install()` accepts.
   - **L2:** the run-log failure note uses §4.5 snake_case codes, not the JS PascalCase.
   - **L3:** a rejection after the run log started carries the log path (`err.log` or the message).
   - **L4:** expose core `BuiltPackages::bind_gated` and use it from napi; add an end-to-end `ConfirmationRequired` test (P10.2 makes a bind reason reachable: a network-only build on a multisite).
   - **N1:** the `allowBindConfirmations` hint in the `ConfirmationRequired` message.
   - **N2:** the stale `BuildOptions.version` doc ("BackWPup: Required").
3. Fresh recheck → merge `--no-ff` into the base → push → CI.

### b. Small follow-ups (fold into P11 or a `fix/` branch)
- P10.2 nit: no test guards the `MAX_PASSES` value (5).
- Docs: the same-second run-log suffix `<UTC>-<op>-2.log` is undocumented in [references/sites.md](../../.claude/skills/apvm-cli/references/sites.md) and the [CLI README](../../crates/cli/README.md).
- Only if it reappears on the VM or CI: a `cli_remote` test exceeded its 10 s fake-ssh `-G` bound under heavy load (seen only on an overloaded Mac; test name not recorded). Fix by design (markers), not by load runs.

### c. P11 — docs and release 3.4.0
See the plan's §14 P11. 3.4.0 also ships fork-and-local-builds: plan `docs/plans/fork-and-local-builds.md` on branch `develop` (not on this branch; `git show origin/develop:docs/plans/fork-and-local-builds.md`). Approved, decisions D1–D11, **not implemented**; its D8 ships both plans in 3.4.0 and its P3 is the combined release. So the 3.4.0 tag waits for it; ask the user which goes first. Expected conflicts: site-deployment already changes `crates/core/src/git/repository.rs`, `git/remote.rs`, `build/runner.rs` and adds `git/command.rs`, all of which that plan touches (its §6 risks says how to reconcile).
 Release notes: let `release-cli.yml` create the release, verify assets (checksums, `--version`), then replace the auto body with hand-written, human-sounding notes (`gh release edit v3.4.0 --notes-file …`): short intro, highlights by what users notice, other fixes, Node/TypeScript section, "worth knowing before you upgrade", compare link. Fact-check claims against the previous tag (`git show v3.3.0:<path>`). No co-author lines anywhere. The version bump forces `SKILL.md`'s version line (a test checks it).

### d. Merge into `develop`, tag, P12
- `develop` has commits the base lacks. Merging `feat/site-deployment` into `develop` (PR or direct) is the user's decision: ask. Until then, all work merges into `feat/site-deployment`.
- The `v3.4.0` tag goes on `develop` after that merge (and after fork-and-local-builds, §2c).
- Then P12 (§14 P12: `.github/workflows/ci.yml`), which also deletes this file and the plan's link to it.

## 3. Decisions a newcomer must respect

All recorded in the plan; read them before touching the area.

| Decision | Where |
|---|---|
| Multisite family switches: a network activation switches siblings off on every site; confirmation reason `network_switch` | §6.9 (multisite row), §6.11, P10.2 audit fixes |
| A removal re-reads subsite activations first (`network_drift` → `state_drifted`; audit M3); executor re-reads siblings before a network activation | P10.2 audit fixes (rounds 1–2) |
| Re-confirm after bind: reasons added by `bind` refuse unless allowed (`bind_gated`, `allow_bind_confirmations`) | P8.5, P8.7, P10.2 |
| No Ctrl-C handler; core's private build dir holds a lock, abandoned dirs (≥ 24 h) are swept | P8.6 audit fixes, L5 |
| Core `RefNotFound` → CLI `invalid_input`; napi status stays `GenericFailure` (deliberate) | P8.6 audit fixes, L2 |
| apvm never runs `chown` (or any change) as root; a foreign owner gets administrator commands | §6.8, change log "Revision 20 follow-up" |
| Two variants of one slug → `VariantConflict` / `variant_conflict` in every front end | §4.5, §6.9, P8.5, P8.6 (L6), P8.7 |
| Public repo: nothing names the QA host (domain, path, alias, admin plugin slugs) | P13 "Public repo rule" |

## 4. Process (user's rules)

- **Per phase:** implement (own worker, own worktree and branch from `feat/site-deployment`) → full adversarial audit by a **fresh** worker → verify each finding is real before fixing → fix → fresh recheck → reconcile with the base and merge `--no-ff` → commit → push → wait for GitHub CI → fix failures → clean up the worktree.
- **Manager:** only orchestrates (spawns, verifies reports, merges, pushes); never implements, fixes or audits. The user authorized the manager, as part of this process, to merge phase branches into `feat/site-deployment` and to push that branch and phase branches. Workers commit only on their own branch and never push.
- **Audit loop:** repeat fix + fresh recheck until no High or Medium remains; Lows are fixed or listed as follow-ups (§2b); if it drags on, ask the user.
- **Workers:** at most 5 at once; auditors always fresh; reuse a worker only when it helps; never kill a running worker. Every worker gets §5 below plus its phase section.
- **Worktrees:** created with orca, always passing `--branch` (orca's default branch name embeds the GitHub user; the user doesn't want that): `orca worktree create --name sd-<phase> --base-branch feat/site-deployment --branch feat/sd-<phase>-<topic> --setup skip`; remove: `orca worktree rm --worktree path:<path> --force --delete-branch`. Unverified: orca running on the Mac and driving the VM over SSH; check on first use how it targets the VM (`--project`/host) and where worktrees land.
- **Commits/pushes:** only as this process says; conventional commits with a good body and **no** co-author line.
- **Never commit:** generated napi files, secrets/tokens, the QA host/path/alias, admin plugin slugs.
- **Quality bar** (the user's global rules, in case they are absent): docs on every item; unit, integration and E2E tests, none ornamental; never weaken a test, and explain any changed test in the commit; verify, don't guess; verify findings before fixing; dense, plain-language docs and reports.

**Current rule (2026-12-01, until the user lifts it):** set because the Mac was overloaded by endpoint-security scanning of every exec, so full gates kept timing out; ask the user whether it still applies on the VM. No full local gates and no pre-push hook; push with `git push --no-verify`; GitHub CI is the gate: watch every run, fix every failure, never skip CI. Workers run targeted checks only (§5.3) and never leave polling shells behind.

## 5. Worker rules (give to every implementer, auditor and fixer)

### 5.1 Scope
- Work only in your worktree (`cd <worktree> && …` in every command, absolute paths for file tools). Never edit, merge or push the base; never touch other worktrees; never push; never `git stash` (the stack is shared).
- Read first: [CLAUDE.md](../../CLAUDE.md), your phase in §14 and every § it references. The plan is the spec: if it disagrees with verified reality, stop and report.
- Reuse helpers (`problem::quoted`, `quoted_path`, allowlist rules, `FakeTransport`, goldens). Local paths in messages use `printable()`/`quoted_path`, never `quoted()` (doubles Windows backslashes).
- Never guess: verify against code, docs (`npx ctx7@latest …`) or real runs. MSRV 1.97: no newer APIs. "Incompatible rustc" errors = stale artifacts: `cargo clean -p <crate>`. New clippy lints in untouched code: report, don't fix.

### 5.2 Safety
- Every apvm/napi run: env prefixed **on each command** (never via `export` or an `&&` chain that can short-circuit; in zsh an unmatched glob once aborted a chain and wrote 41 fake servers into the real `~/.apvm`): `APVM_CACHE_DIR=$T/cache APVM_INVENTORY=$T/inv.json HOME=$T apvm …`, `T` = `<worktree>/target/tmp-<name>` created in a separate command. Keep `RUSTUP_HOME`/`CARGO_HOME` real when overriding `HOME`. No globs in cleanup commands (if zsh, an unmatched glob aborts the line).
- No CPU load generators, busy loops or stress tests (24 of them once froze the machine). Fix flakiness by design (markers, not wall clock). If a load check is truly needed: ≤ 2 loops, 60 s cap, foreground.
- Kill only PIDs you started; no broad `pkill -f`/`killall`. Leave no background, stopped or polling processes.
- Disk: use only the worktree's `target/`; no extra `CARGO_TARGET_DIR`s or target copies (1.5–4.5 GB each; a full disk once failed a build test like a code bug). Check `df -h` before long builds; stop and report under 8 GB free. On a build-test failure, grep for `No space left` first.
- Generated napi files: if a build regenerates them, `git checkout -- index.js index.d.ts $(git ls-files '*.node')` before committing.
- Docker harness only if the phase needs it, with the ports assigned in the prompt (one pair per worker), and `harness.sh down` when done.
- The real QA sites only if the prompt allows it (user: usable for final real-site testing; be careful, breaking a QA site is acceptable, never break the server: no server config, packages or services changes).
- Commits only on your branch, conventional, good body, no co-author/attribution trailer.

### 5.3 Validation (targeted, per the current rule)
```sh
cargo fmt --check; echo fmt=$?
cargo clippy --all-targets --all-features -- -D warnings; echo clippy=$?
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked; echo doc=$?   # exact pre-push/CI docs check; plain `cargo doc` misses private intra-doc links
cargo test -p <touched crate> [--test <file>]                                       # touched crates/files only
```
Plus the affected E2E tests and vitest files (§7). Read `$?` directly, not through a pipe (if zsh: no `PIPESTATUS`). Never weaken a test to pass it.

### 5.4 Report (final message)
Branch, commit sha(s), files changed (short), done vs plan, deviations and why, validation results with exact pass/fail counts, open questions, disk left.

## 6. Technical pitfalls (verified earlier)

- **napi, no `async fn(&self)`:** a `#[napi] async fn` on `&self` keeps a native borrow; a worker thread exiting mid-call aborts Node. Write `fn x<'env>(&self, env: &'env Env, …) -> Result<PromiseRaw<'env, T>>` with `#[napi(ts_return_type = "Promise<T>")]` and `env.spawn_future`. `__tests__/contracts.test.ts` covers every method from a worker.
- **napi custom `err.code` on async:** an `async fn` returning a custom status does not compile. Use `env.spawn_future_with_callback`: the callback maps the inner `Err` with `env.create_error`, sets `code`, returns `napi::Error::from(obj.to_unknown())`.
- **napi `Function::apply`:** a bare tuple is passed as one array argument (use `FnArgs<(A, B)>` and `(a, b).into()`); `apply` leaves a thrown JS exception pending: clear it (`error::clear_pending_exception` in `crates/napi`).
- **SQLite:** never rename an open `apvm.db` (SIGBUS in and across processes; repair resets in place). A raw `std::fs` open/close of `apvm.db` drops the process's SQLite POSIX locks: cross-process cache tests damage and repair in child processes (`cross_process_child` in `crates/core/tests/cache_e2e.rs`). Two addon copies in one process = two SQLites = SIGBUS.
- **Linux ETXTBSY:** a test that writes a file then executes it flakes on Linux ("Text file busy"). Use `spawn_retrying_busy` (`crates/cli/tests/common/mod.rs`) or the `refresh_retrying_busy` pattern (`update.rs` tests). Scripts run via `sh -c` are safe.
- **Offline cache seeding:** `<cache>/<project>/commits/<version>/<7+ hex>/<file>.zip` + empty `<cache>/.apvm.lock` + garbage (or no) `apvm.db`, then `apvm cache repair` / napi `repair()`. Always under a throwaway `APVM_CACHE_DIR`.
- **Network-dependent napi tests:** three tests in `__tests__/apvm.test.ts` build live from GitHub. "Couldn't connect to server" has been a network drop, not code: probe (`curl --connect-timeout 6` to github.com vs another host) and re-run before debugging.
- **Imagify build test** (`builds imagify from develop …`): its upstream cause (wp-media/imagify-plugin#1289) is closed. Locally it needs PHP ≥ 8.2 (a `roave/security-advisories` conflict with 8.1) and takes ≈ 480 s of its 600 s limit, so it times out under load: re-run it alone; a timeout is never a reason to bypass.
- **Agent `isolation: worktree`** (Agent tool) branches from the main checkout's `develop` and nests under it (clippy picks up the wrong `clippy.toml`). Use orca worktrees from the base instead.
- **apvm-cli skill:** CLI surface changes update `.claude/skills/apvm-cli/` in the same change; files are embedded in the binary (`SKILL_FILES` in `crates/cli/src/commands/skill/embedded.rs` and `crates/cli/tests/cli_lifecycle.rs`). Details: [CLAUDE.md](../../CLAUDE.md).

## 7. Commands

```sh
# CI
gh run list --branch feat/site-deployment --limit 5
gh run watch <run-id> --exit-status          # foreground; don't leave it running
gh run view <run-id> --log-failed
gh run rerun <run-id> --failed

# E2E harness (Docker); env eval'd in the same command as the tests
APVM_E2E_SSH_PORT=27NN APVM_E2E_HTTP_PORT=87NN tests/e2e/sites/harness.sh up
tests/e2e/sites/harness.sh reset             # or: reset <site>
eval "$(tests/e2e/sites/harness.sh env)" && cargo test -p apvm-sites --locked --test install_e2e
tests/e2e/sites/verify.sh
tests/e2e/sites/harness.sh down

# napi (vitest isolates APVM_CACHE_DIR/APVM_INVENTORY via __tests__/setup.ts; prefix anyway for manual runs)
npm ci
npm run build
APVM_CACHE_DIR=$T/cache APVM_INVENTORY=$T/inv.json npx vitest run __tests__/sites-install-build.test.ts
npm run typecheck
git checkout -- index.js index.d.ts $(git ls-files '*.node')
```
Harness details: [tests/e2e/sites/README.md](../../tests/e2e/sites/README.md). Each checkout gets its own compose project; parallel harnesses need different ports (QA mirror: base + 1000).

## 8. Environment (new Linux machine)

- Ubuntu-like distro (OrbStack VM); repo on the VM's own disk; ≈ 100 GB+ free.
- `build-essential pkg-config libssl-dev perl make` (`perl`/`make` for vendored OpenSSL with `--all-features`); `cmake` recommended (unverified whether required).
- rustup stable with `rustfmt` and `clippy` (MSRV 1.97).
- Node 24 (engines ≥ 22.22.1) and npm; `npm ci`.
- `git bash zip unzip rsync curl tar`.
- PHP 8.4 (≥ 8.4.28; older releases fail Imagify's `roave/security-advisories`) with `zip curl mbstring xml openssl`; composer (`COMPOSER_MEMORY_LIMIT=-1`); `npm install --global gulp-cli` (plugin builds).
- Docker Engine with the compose plugin.
- `shellcheck openssh-client procps util-linux` (`script`) `sqlite3`.
- git identity configured; `gh` authenticated (scopes `repo`, `workflow`); a GitHub token for private BackWPup builds (`gh auth token`, or `GITHUB_TOKEN`/`GH_TOKEN`).
- QA access (not in the repo; ask the user for the values, then recreate): the `<qa-alias>` entry in `~/.ssh/config`; `tests/e2e/sites/.state/qa.env` (`APVM_QA_SSH_ALIAS`, `APVM_QA_SITE_PATH`); optional `.state/qa.plugins.local` and `APVM_E2E_BACKWPUP_HELPER_REPO` (QA mirror, plan P13). Permission: §5.2.
- claude CLI; orca runs on the Mac host and reaches the VM over SSH (unverified, §4).
- macOS coverage comes from GitHub CI.
