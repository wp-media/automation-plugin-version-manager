# Agent skill targets — install the `apvm-cli` skill for every agent, not only Claude Code

Status: **planned, audited** (2026-12-09). Ships in the next minor release (3.5.0, alongside [build-sources](build-sources.md); no separate version bump).

---

## TL;DR

| | |
|---|---|
| **Problem** | `apvm skill install\|uninstall`, `apvm update` and `apvm uninstall` only know `.claude/skills/apvm-cli`, which only Claude Code reads. Codex, OpenCode, Gemini CLI, Copilot… never see the skill. |
| **Goal** | The same skill also goes to the **shared, vendor-neutral directory**: `./.agents/skills/apvm-cli` (project) and `~/.agents/skills/apvm-cli` (global). Nothing specific to any one agent. |
| **Why `.agents`** | The one location Codex, OpenCode, Gemini CLI and GitHub Copilot all document (F1). Claude Code does not read it (F2), so `.claude` stays. |
| **`apvm skill`** | New `--target <all\|claude\|agents>` on `install` and `uninstall`, default `all`, in both scopes (project-local by default, global with `-g`, as today). |
| **`apvm update`** | As today, **global only** (project copies can't be discovered). Refreshes every installed global target; never creates a missing one (a hint says how). From 3.4.0, the old binary runs `skill install --global` → the new binary writes both global targets, but only if `~/.claude/skills/apvm-cli` already existed. |
| **`apvm uninstall`** | Removes every global target found (same guards). Project copies kept, as today; the "kept" text names both paths. |
| **Safety** | Install becomes fail-closed: never deletes an existing directory that isn't a skill (no `SKILL.md`). A symlink at the destination (incl. dangling) is replaced by a real copy, never followed. |
| **Content** | Same bytes for both targets (one embedded copy). No per-agent variants. |
| **Deps** | None. |
| **Phases** | P1.1 core (paths, detection, fs safety) → P1.2 `skill --target` + docs → P2 `update` ∥ P3 `uninstall` → P4 cross-agent check + cleanup. |

---

## 1. Facts (verified 2026-12-09)

| # | Fact | Source |
|---|---|---|
| F1 | `~/.agents/skills` (user) and `.agents/skills` (project) are read by **Codex** ("`USER` \| `$HOME/.agents/skills`"; repo: `.agents/skills` from cwd up to the repo root), **OpenCode** ("Global compatibility \| `~/.claude/skills`, `~/.agents/skills`"; project likewise), **Gemini CLI** ("`~/.gemini/skills/` or the `~/.agents/skills/` alias"; the alias wins within a tier), **GitHub Copilot** (personal "`~/.copilot/skills` or `~/.agents/skills`"; project `.github/skills`, `.claude/skills`, `.agents/skills`). | [Codex](https://learn.chatgpt.com/docs/build-skills.md), [OpenCode](https://opencode.ai/docs/skills/), [Gemini CLI](https://geminicli.com/docs/cli/skills/), [Copilot](https://docs.github.com/en/copilot/concepts/agents/about-agent-skills) |
| F2 | Claude Code reads only `~/.claude/skills/<name>/` and `.claude/skills/<name>/`. | [Claude Code skills](https://code.claude.com/docs/en/skills) |
| F3 | The Agent Skills spec defines the folder (`<name>/SKILL.md`, `name` = dir name, `description` 1–1024 chars) but **no install location**. Our `description` is 853 chars; `apvm-cli` is a valid name. | [agentskills.io/specification](https://agentskills.io/specification) |
| F4 | `SKILL.md` also has Claude-only frontmatter (`when_to_use`, `allowed-tools: Bash(apvm *)`). Codex requires only `name` + `description`; OpenCode V2 does not enforce the spec's limits. How each agent treats unknown keys is **not documented** → checked in P4. | Codex/OpenCode docs |
| F5 | Duplicates: OpenCode reads `~/.claude/skills` and `~/.agents/skills` ("the source registered later supplies the skill"). Copilot reads `.claude/skills` and `.agents/skills` in a project; same-name handling undocumented. | OpenCode, Copilot docs |
| F6 | Cursor: support for `.agents/skills` **unverified** (its docs URL redirects off-site). Never claimed in user-facing text. | — |
| F7 | Code today: `skill/fs_ops.rs::resolve_dest_dir(global, home, cwd)` hardcodes `.claude`; `skill/mod.rs::detect_global_installation() -> Option<PathBuf>` feeds `update.rs` step 7 (`SKILL_REFRESH_ARGS = ["skill","install","--global"]`, `run_skill_refresh`) and `uninstall.rs` steps 2/4. Only callers of the skill module: `main.rs`, `update.rs`, `uninstall.rs`. | code |
| F8 | `stage_and_swap` (`fs_ops.rs` ~188) tests `dest.is_dir()`/`exists()`, which follow links: a **dangling symlink** at `dest` is skipped, then `rename(staging, dest)` fails with `ENOTDIR` (reproduced). It also `remove_dir_all`s any existing directory **without** a `SKILL.md` check (only uninstall checks). | code + repro |
| F9 | `skill_documents_every_flag` (`embedded.rs`) fails unless every flag (here `--target`) is mentioned in SKILL.md under a heading naming `apvm skill` or on a line with `apvm skill install`/`uninstall`. | code |
| F10 | `Sandbox::run` executes the cargo-built binary; `apvm uninstall` tests must use `sandbox.installed_copy()` + `run_binary` (as `cli_lifecycle.rs` ~191 does), or they delete the build output. | `tests/common/mod.rs` |

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | Shared target = `.agents/skills/apvm-cli` / `~/.agents/skills/apvm-cli`. No per-agent dirs (`~/.codex`, `~/.config/opencode`, `~/.gemini`, `~/.copilot`). | F1: the only location all four documented agents share. |
| D2 | `--target` = clap `ValueEnum` `SkillTargetArg { All, Claude, Agents }`, default `all`, on `install` and `uninstall`. | Opt-out for users who want one place (F5). No flags = works everywhere. |
| D3 | Real copies, not symlinks. | Uninstall's guards refuse symlinks; copies keep each target independent and atomic. |
| D4 | One embedded copy; identical bytes in both targets. | No new maintenance surface. Only if P4 proves an agent rejects the Claude-only frontmatter (F4): a separate plan for an install-time frontmatter filter on the `agents` target. |
| D5 | Multi-target `install`/`uninstall` tries **every** requested target, then exits non-zero if any failed, naming each result. | One broken dir must not block the other copy; failures stay visible. |
| D6 | `apvm update` stays **global only** (user decision). It refreshes exactly the installed global targets and never creates a missing one. When one of two is installed (and the other's path is empty), it prints once per update: `Other agents can use it too: apvm skill install -g --target <missing>`. Only a real dir with `SKILL.md` is refreshed; a symlink (even dangling), a dir without `SKILL.md` or a file at a target is never written, only reported (dim `… is not an apvm-installed skill (<reason>) — not refreshed`). | Respects a deliberate `--target`/uninstall; the hint makes the new target discoverable. The repeat is a known trade-off (see Risks). |
| D7 | Install is fail-closed (F8): an existing **real directory without `SKILL.md`** at a target is refused with a manual-removal hint (same wording style as uninstall). A **symlink** (live or dangling) is removed with `remove_file` (the link only) and replaced by a real copy. A stray regular file keeps today's behavior (replaced; existing test `install_replaces_stray_file_at_destination`). | `.agents/skills` is a shared folder apvm never owned; the 3.4.0→3.5.0 migration writes there without the user acting. Security first. |
| D8 | User-facing wording: "agent skill" (was "Claude Code skill"); per-target labels `Claude Code` and `other agents (.agents)`. | Text must be true for both targets. |
| D9 | Arg lists the update passes to the new binary are a **permanent contract**: `skill install --global` (sent by 3.4.0) and `skill install --global --target <all\|claude\|agents>` (sent from 3.5.0). Frozen tests parse each with the real `Cli`; never break them. | An old binary always spawns the newest one. |

## 3. Risks and mitigations

| Risk | Mitigation |
|---|---|
| An agent rejects/mis-parses `when_to_use`/`allowed-tools` (F4). | P4 checks each available agent; finding → D4 follow-up plan. |
| Duplicate listing in Copilot/OpenCode (F5). | Identical content; `--target` keeps one. Documented in SKILL.md. |
| 3.4.0→3.5.0 creates `~/.agents/skills/apvm-cli` for users who had the global Claude copy. | Intended one-time migration; D7 guarantees it never deletes foreign data. Listed in the 3.5.0 release notes (build-sources P4 release step; README "Releasing"). |
| D6 hint repeats every update for users who removed a target on purpose. | One dim line, accepted. Revisit if users complain. |
| User symlinked `~/.agents/skills` (the **parent**) → `~/.claude/skills`: both targets are the same dir; `--target agents` also affects the Claude copy, and both staging dirs coincide. | Targets run sequentially (no race); result is still one valid copy. Documented in SKILL.md/README. Test: install `all` through a parent symlink succeeds. |
| User symlinked `~/.agents/skills/apvm-cli` → the `.claude` copy; default uninstall removes `.claude` and refuses the link → dangling. | D7: next install replaces the dangling link. Uninstall's refusal message (existing) tells the user to delete the link. Tests: live link → dir, link → file, dangling link. |
| Recursive delete at a wrong path. | `ensure_skill_dir_name` stays on every delete; D7; per-target path tests under temp `HOME`/cwd. |
| Global install reading the cwd (update spawns it from any cwd, possibly deleted). | Keep cwd lookup only for local scope; unit test that global resolution never needs the cwd. |
| Tests touching the real `~/.agents`. | Unit tests use temp dirs; integration tests use `Sandbox` (`HOME` overridden); F10 for `apvm uninstall`. |
| Docs drift. | Every phase lists its doc files; F9 test enforces `--target` in SKILL.md. |

## 4. Stack

Rust 1.97+ / edition 2024, clap 4 (`ValueEnum`), existing `directories`; `tempfile` in tests. No new dependency.

## 5. Phases

| Phase | Depends | Parallel with |
|---|---|---|
| P1.1 | — | — |
| P1.2 | P1.1 | — |
| P2 | P1.2 | P3 (different doc sections; rebase the second) |
| P3 | P1.2 | P2 |
| P4 | P2, P3 | — |

### P1.1 — Core: targets, paths, detection, install safety · S · medium

**Goal:** pure, unit-tested building blocks; no CLI change visible yet.

Files: `crates/cli/src/commands/skill/{fs_ops.rs,mod.rs}`; call sites only in `update.rs`, `uninstall.rs`.

1. `fs_ops.rs`: `pub enum SkillTarget { Claude, Agents }` with `ALL: [SkillTarget; 2]`, `dir_name()` (`.claude`/`.agents`), `label()`. `resolve_dest_dir(target, global, home, cwd)` → `<home|cwd>/<dir_name>/skills/apvm-cli`.
2. D7 in `stage_and_swap`: branch on `fs::symlink_metadata(dest)`: NotFound → nothing; symlink → `remove_file`; dir without `SKILL.md` → `Error::Skill` (refuse; check it **before** staging so nothing is written; staging cleanup as today); dir with `SKILL.md` → `remove_dir_all`; other file → `remove_file`.
3. `mod.rs`: replace `detect_global_installation()` with `detect_global_installations() -> Vec<(SkillTarget, PathBuf)>` over pure `detect_global_installations_in(home)` (lstat, `ALL` order). Keep `remove_installation`. Keep global resolution independent of the cwd.
4. Adapt the two callers minimally so they compile with today's behavior per target (update: refresh when any is found, still `SKILL_REFRESH_ARGS`; uninstall: loop over found ones).
5. Unit tests: path per target × scope; global needs no cwd; detection none/one/each/both/stray/dangling link; D7 cases: dangling link, link → dir, link → file, dir without `SKILL.md` refused and left intact, dir with `SKILL.md` replaced; installing both targets leaves no staging dir; parent-symlink case.

**DoD:** validation suite passes; existing tests unchanged (if one asserts the old silent replace of a dir without `SKILL.md`, stop and report before changing it).

### P1.2 — `apvm skill --target` · S · easy

**Goal:** `apvm skill install|uninstall [-g] [--target all|claude|agents]`.

Files: `skill/mod.rs`, `main.rs` (help text, D8), `update.rs` (test pattern only), `tests/cli_lifecycle.rs`, `tests/common/mod.rs`, `.claude/skills/apvm-cli/SKILL.md`, `crates/cli/README.md`, `README.md`, `install.sh` (wording, ~10, ~454), `CLAUDE.md` (flag list: `--target`).

1. `SkillTargetArg` (D2) + `targets()`; `#[arg(long, value_enum, default_value_t = SkillTargetArg::All)] target` on both actions.
2. `install`/`uninstall` loop over targets per D5: print destination + outcome per target; the git-repo warning once; error lists failed targets.
3. Compile fallout: existing parse tests in `skill/mod.rs` and `update.rs` (`Install { global: … }` patterns) gain `target` — compile-only edit, explained in the commit.
4. Tests:
   - Unit: parse each `--target` value, default `all`, invalid value rejected, with/without `-g`.
   - Integration (`Sandbox`; add `local_agents_skill_dir`/`global_agents_skill_dir`, update its docs): default install writes both, byte-exact, in each scope; `--target claude|agents` writes only that one; default uninstall removes both, keeps siblings in both trees, idempotent; one target refused (dir without `SKILL.md`) → the other still done, exit non-zero, refused dir intact.
5. Docs (same change, F9): SKILL.md `apvm skill` heading/table/examples (both targets, both scopes, which agents read `.agents`: only F1's four), duplicate note (F5), parent-symlink note; `crates/cli/README.md` command table + skill section (also fix its stale "after `apvm update`, re-run `apvm skill install`" line: update refreshes the global copies itself); root `README.md` ~22, ~41, ~398–409; `install.sh` wording.

**DoD:** validation suite passes; `apvm skill install --help` shows `--target`.

### P2 — `apvm update` refreshes every installed global target · XS · easy

**Goal:** update step 7 per D6/D9. Global only.

Files: `update.rs`; `update` paragraphs in SKILL.md, `crates/cli/README.md`, `README.md` (~42, ~417).

1. Pure `skill_refresh_args(installed: &[SkillTarget]) -> Option<[&'static str; 5]>`: none → `None`; both → `skill install --global --target all`; one → `--target claude|agents`.
2. Pure `missing_target_hint(installed) -> Option<String>` (D6).
3. `run_skill_refresh(binary, args)`. Success line names each refreshed target; the failure warning's manual command is built from the same args (so it never creates a missing target).
4. Tests: args per input; D9 frozen tests (legacy `["skill","install","--global"]` → `Install { global: true, target: All }`; each `--target` form → that target); hint none/one/both; success/failure text; existing script-based `run_skill_refresh` tests check the new args.

**DoD:** validation suite passes.

### P3 — `apvm uninstall` removes every global target · XS · easy

**Goal:** the plan lists, and step 4 removes, each found global target; per-target failure non-fatal. Project copies kept, as today.

Files: `uninstall.rs`, `tests/cli_lifecycle.rs`; `uninstall` paragraphs in SKILL.md, `crates/cli/README.md`, `README.md` (~440).

1. Extract plan rendering to a pure fn returning lines: one `Skill  :` row per found global target with its label; "kept" line names `./.claude/skills/apvm-cli` and `./.agents/skills/apvm-cli`, hint `apvm skill uninstall` (removes both by default).
2. Removal loop: `Removed` → success naming the target; error → warn, continue.
3. Tests: plan lines none/one/both; integration via `installed_copy()` + `run_binary` (F10): `apvm uninstall -y` removes both global dirs, keeps siblings; a refused target (symlink) warns and the other is still removed.

**DoD:** validation suite passes.

### P4 — Cross-agent check + cleanup · XS · easy

**Goal:** confirm in real agents; trim this plan.

1. For each agent available locally (Codex, OpenCode, Gemini CLI, Copilot CLI): `apvm skill install -g` and, in a throwaway git repo, `apvm skill install`; check the agent lists/loads `apvm-cli` in each scope. Prefer a listing mode that needs no login; a throwaway `HOME` hides agent logins, so if one is needed use the real `HOME` with `--target agents` and uninstall afterwards (ask the user first: it touches the real `~/.agents`). Record checked agents and results here; unavailable = "not checked", never assumed.
2. Frontmatter rejection (F4) → D4 follow-up plan; no content change here.
3. Trim implementation detail from this plan; keep facts, decisions, results.

**DoD:** results recorded; validation suite passes.
