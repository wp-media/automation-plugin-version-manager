# Agent skill targets — install the `apvm-cli` skill for every agent, not only Claude Code

Status: **done, released in 3.5.0** (implemented 2026-12-09, released 2026-12-22 UTC): P1.1–P3 merged into `develop`; P4 cross-agent check recorded in §4. Shipped alongside [build-sources](build-sources.md) (no separate version bump).

---

## TL;DR

| | |
|---|---|
| **Problem** | `apvm skill install\|uninstall`, `apvm update` and `apvm uninstall` only knew `.claude/skills/apvm-cli`, the only location Claude Code reads. Codex and Gemini CLI never saw the skill (OpenCode and Copilot read some `.claude` paths, F1/F5). |
| **Result** | The same skill also goes to the **shared, vendor-neutral directory**: `./.agents/skills/apvm-cli` (project) and `~/.agents/skills/apvm-cli` (global). Nothing specific to any one agent. |
| **Why `.agents`** | The one location Codex, OpenCode, Gemini CLI and GitHub Copilot all document (F1). Claude Code does not read it (F2), so `.claude` stays. |
| **`apvm skill`** | `--target <all\|claude\|agents>` on `install` and `uninstall`, default `all`, in both scopes (project-local by default, global with `-g`). |
| **`apvm update`** | **Global only** (project copies can't be discovered). Refreshes exactly the installed global targets — only a real dir with `SKILL.md`; anything else at a target is reported, never written — and never creates a missing one (a hint says how, D6). From 3.4.0, the old binary runs `skill install --global` → the new binary writes both global targets, but only if `~/.claude/skills/apvm-cli` already existed. |
| **`apvm uninstall`** | Removes every global target found (same guards), once per physical dir. Project copies kept; the "kept" text names both paths. |
| **Safety** | Install is fail-closed: never deletes an existing directory that isn't a skill (no `SKILL.md`). A symlink at the destination (incl. dangling) is replaced by a real copy, never followed. |
| **Content** | Same bytes for both targets (one embedded copy). No per-agent variants. |
| **Verified** | Codex 0.175.0 and OpenCode 2.5.1 list it from both `.agents` scopes and accept the Claude-only frontmatter (§4). Gemini CLI, Copilot CLI: not checked. |

---

## 1. Facts (verified 2026-12-09)

| # | Fact | Source |
|---|---|---|
| F1 | `~/.agents/skills` (user) and `.agents/skills` (project) are read by **Codex** ("`USER` \| `$HOME/.agents/skills`"; repo: `.agents/skills` from cwd up to the repo root), **OpenCode** ("Global compatibility \| `~/.claude/skills`, `~/.agents/skills`"; project likewise), **Gemini CLI** ("`~/.gemini/skills/` or the `~/.agents/skills/` alias"; the alias wins within a tier), **GitHub Copilot** (personal "`~/.copilot/skills` or `~/.agents/skills`"; project `.github/skills`, `.claude/skills`, `.agents/skills`). | [Codex](https://learn.chatgpt.com/docs/build-skills.md), [OpenCode](https://opencode.ai/docs/skills/), [Gemini CLI](https://geminicli.com/docs/cli/skills/), [Copilot](https://docs.github.com/en/copilot/concepts/agents/about-agent-skills) |
| F2 | Claude Code reads only `~/.claude/skills/<name>/` and `.claude/skills/<name>/`. | [Claude Code skills](https://code.claude.com/docs/en/skills) |
| F3 | The Agent Skills spec defines the folder (`<name>/SKILL.md`, `name` = dir name, `description` 1–1024 chars) but **no install location**. Our `description` is 853 chars; `apvm-cli` is a valid name. | [agentskills.io/specification](https://agentskills.io/specification) |
| F4 | `SKILL.md` also has Claude-only frontmatter (`when_to_use`, `allowed-tools: Bash(apvm *)`). Codex requires only `name` + `description`; OpenCode V2 does not enforce the spec's limits; unknown-key handling is undocumented. Observed: both accept it (§4). | Codex/OpenCode docs, §4 |
| F5 | Duplicates: OpenCode reads `~/.claude/skills` and `~/.agents/skills` ("the source registered later supplies the skill"; one entry, §4). Copilot reads `.claude/skills` and `.agents/skills` in a project; same-name handling undocumented. | OpenCode, Copilot docs |
| F6 | Cursor: support for `.agents/skills` **unverified** (its docs URL redirects off-site). Never claimed in user-facing text. | — |
| F7 | Before P1.1, install tested `dest` with link-following calls (a dangling symlink made `rename` fail with `ENOTDIR`) and `remove_dir_all`ed any existing dir without a `SKILL.md` check. Fixed by D7. | code + repro |
| F8 | `skill_documents_every_flag` (`embedded.rs`) fails unless every `apvm skill` flag (incl. `--target`) is mentioned in SKILL.md. | code |
| F9 | `Sandbox::run` executes the cargo-built binary; `apvm uninstall` tests must use `sandbox.installed_copy()` + `run_binary`, or they delete the build output. | `tests/common/mod.rs` |

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | Shared target = `.agents/skills/apvm-cli` / `~/.agents/skills/apvm-cli`. No per-agent dirs (`~/.codex`, `~/.config/opencode`, `~/.gemini`, `~/.copilot`). | F1: the only location all four documented agents share. |
| D2 | `--target` = clap `ValueEnum` `SkillTargetArg { All, Claude, Agents }`, default `all`, on `install` and `uninstall`. | Opt-out for users who want one place (F5). No flags = works everywhere. |
| D3 | Real copies, not symlinks. | Uninstall's guards refuse symlinks; copies keep each target independent and atomic. |
| D4 | One embedded copy; identical bytes in both targets. | No new maintenance surface. Only if an agent rejects the Claude-only frontmatter (F4): a separate plan for an install-time frontmatter filter on the `agents` target. None found so far (§4). |
| D5 | Multi-target `install`/`uninstall` tries **every** requested target, then exits non-zero if any failed, naming each result. | One broken dir must not block the other copy; failures stay visible. |
| D6 | `apvm update` stays **global only** (user decision). It refreshes exactly the installed global targets and never creates a missing one. When exactly one is installed and nothing is at the other's path, it prints once per update: `Other agents can use it too: apvm skill install -g --target <missing>`. Only a real dir with `SKILL.md` is refreshed; a symlink (even dangling), a dir without `SKILL.md` or a file is never written, only reported (dim `<label>: <path> is not an apvm-installed skill (<reason>) — not refreshed`). | Respects a deliberate `--target`/uninstall; the hint makes the new target discoverable. The repeat is a known trade-off (see Risks). An entry whose lstat fails is not detected, so never written. |
| D7 | Install is fail-closed (F7): an existing **real directory without `SKILL.md`** at a target is refused before anything is written, with a manual-removal hint. A **symlink** (live or dangling) is removed as a link and replaced by a real copy. A stray regular file is replaced. | `.agents/skills` is a shared folder apvm never owned; the 3.4.0→3.5.0 migration writes there without the user acting. Security first. |
| D8 | User-facing wording: "agent skill" (was "Claude Code skill"); per-target labels `Claude Code` and `other agents (.agents)`. | Text must be true for both targets. |
| D9 | Arg lists the update passes to the new binary are a **permanent contract**: `skill install --global` (sent by 3.4.0) and `skill install --global --target <all\|claude\|agents>` (sent from 3.5.0). Frozen `d9_*` tests in `update.rs` parse each with the real `Cli`; never break them. | An old binary always spawns the newest one. |

## 3. Risks and mitigations

| Risk | Mitigation |
|---|---|
| An agent rejects/mis-parses `when_to_use`/`allowed-tools` (F4). | Codex and OpenCode accept them (§4). Gemini CLI/Copilot not checked: a rejection there → D4 follow-up plan. |
| Duplicate listing (F5; Codex across scopes, §4). | Identical content; `--target` or uninstalling one scope keeps one. Documented in SKILL.md and both READMEs. |
| 3.4.0→3.5.0 creates `~/.agents/skills/apvm-cli` for users who had the global Claude copy. | Intended one-time migration; D7 guarantees it never deletes foreign data. Listed in the 3.5.0 GitHub release notes ([build-sources P4](build-sources.md#p4--release-350--xs--easy--depends-p11p37); the repo keeps no changelog). |
| D6 hint repeats every update for users who removed a target on purpose. | One dim line, accepted. Revisit if users complain. |
| User symlinked `~/.agents/skills` (the **parent**) → `~/.claude/skills`: both targets are the same dir. | Targets run sequentially, result is one valid copy; `apvm uninstall` groups both paths and removes the dir once. Documented in SKILL.md/READMEs. |
| User symlinked `~/.agents/skills/apvm-cli` → the `.claude` copy; uninstall removes `.claude` and refuses the link → dangling. | D7: next install replaces the dangling link; update reports it and never writes there; uninstall's refusal tells the user to delete the link. |
| Recursive delete at a wrong path. | `ensure_skill_dir_name` on every delete; D7; per-target path tests under temp `HOME`/cwd. |
| Global install reading the cwd (update spawns it from any cwd, possibly deleted). | Global resolution ignores the cwd (unit-tested). |
| Tests touching the real `~/.agents`. | Unit tests use temp dirs; integration tests use `Sandbox` (`HOME` overridden); F9 for `apvm uninstall`. |

## 4. Results (P4, 2026-12-09)

Method: `cargo build -p apvm`; in a throwaway `HOME`, `apvm skill install -g` (both targets; plus separate homes with `-g --target agents` and `-g --target claude`) and, in a throwaway git repo, `apvm skill install` (plus a repo with `--target agents`). Each agent ran under `env -i` with `HOME`/`XDG_*`/`CODEX_HOME` inside that tree, in `unshare -rn` (no network; loopback only for OpenCode's local server): no login, no model call.

| Agent | Version | Listing used | Global `~/.agents` | Project `.agents` | Frontmatter (F4) | Duplicates (F5) |
|---|---|---|---|---|---|---|
| Codex | 0.175.0 | `codex debug prompt-input` (renders the model-visible skills list locally) | listed (from a non-repo cwd) | listed (empty `HOME`) | accepted: listed with its full description, no warning. Control: a skill without `description` is dropped silently; one with `when_to_use`/`allowed-tools`/an unknown key is listed | global + project both installed → listed **twice** (one per root). `.claude` not read (F1) |
| OpenCode | 2.5.1 | `opencode serve` (local) + `opencode api GET /api/skill` (polled: the list fills in asynchronously) | listed (`--target agents` home) | listed (`--target agents` repo, empty `HOME`) | accepted: listed with its 853-char description; no skill warning in debug logs | one entry in every case: `.agents` copy wins over `.claude` (global and project); a `.claude`-only home lists the `.claude` copy |
| Gemini CLI | — | not installed | not checked | not checked | not checked | not checked |
| Copilot CLI | — | not installed | not checked | not checked | not checked | not checked |

No frontmatter rejection found → no D4 follow-up needed for the checked agents.

## 5. Delivered

| Phase | What shipped |
|---|---|
| P1.1 | `SkillTarget { Claude, Agents }`, per-target `resolve_dest_dir` (global ignores the cwd), `detect_global_installations`, fail-closed install (D7). |
| P1.2 | `apvm skill install\|uninstall --target all\|claude\|agents` (D2, D5), D8 wording; SKILL.md, READMEs, `install.sh`, `CLAUDE.md` flag list. |
| P2 | `apvm update` step 7 refreshes exactly the installed global targets (D6), frozen D9 arg-list tests. |
| P3 | `apvm uninstall` removes every global target once per physical dir; per-target failures only warn; "kept" line names both project paths. |
| P4 | Cross-agent check (§4); duplicate notes corrected to observed behavior; plan trimmed. |
