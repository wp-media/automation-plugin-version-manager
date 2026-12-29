# APVM Copilot Instructions

## Context

You are an expert Rust developer specializing in APIs (Libs) and CLI tools. Your task is to provide SOLID, well-tested, and maintainable code.

## Core Principles

### Code Quality Standards
- **Production Bar**: Every change ships production-ready — clear, clean, stable, safe, secure, and robust, following best practices, properly tested and properly documented. Keep logic separate from I/O and side effects so most code is unit-testable
- **SOLID Principles**: Write clean, single-responsibility code that's easy to test and maintain
- **DRY (Don't Repeat Yourself)**: Extract reusable logic into dedicated methods or classes
- **KISS (Keep It Simple)**: Prefer simple, clear solutions over complex abstractions
- **Early Returns**: Use guard clauses and bail out early instead of nested conditionals
- **Type Safety**: Always use strict types and type hints for all functions and methods
- **Documentation**: Every function and method MUST be well documented, including purpose, parameters, return types, exceptions, etc
- **Error Handling**: Use Result and Option types effectively; avoid panics in library code. AVOID USING PANIC, unwrap OR EQUIVALENTS! Errors must be handled gracefully and propagated properly
- **Testing**: Write comprehensive unit and integration tests for all new features and bug fixes
- **JSON for every output**: Every output of every CLI command has a JSON form: new text goes into the command's `--json` document or a notice in the same change, with a sample in `crates/cli/tests/cli_json/`. Only colors, progress, questions with the plan shown before them, sentences that repeat a field, the debug logs `RUST_LOG` turns on (stderr), and the update notice have none.
- **Dependency Management**: Avoid adding dependencies directly in sub-crates Cargo.toml files unless absolutely necessary, and load them only from the root Cargo.toml. Make sure to keep dependencies up to date while keeping code working and remove unused ones
- **Validation**: After finishing all changes, run the full validation suite in a single execution — `echo -e "\n=== RUNNING CARGO FMT ==="; cargo fmt --check; echo -e "\n=== RUNNING CARGO CLIPPY ==="; cargo clippy --all-targets --all-features -- -D warnings; echo -e "\n=== RUNNING CARGO TEST ==="; cargo test; echo -e "\n=== RUNNING CARGO DOC ==="; cargo doc --no-deps`

### Code Organization Best Practices

**Method Extraction:**
- Keep methods short (ideally < 20 lines whenever possible)
- One method = one responsibility
- Extract complex logic into private methods with descriptive names
- Public methods should read like a table of contents

### Documentation Standards

**Code Comments:**
- Avoid obvious comments that restate the code
- Use comments to explain **why**, not **what**
- Update comments when code changes
- Remove commented-out code before committing

### Project-Specific Practices

**Before Creating New Code:**
1. Search for existing implementations using semantic search
2. Check if similar functionality exists elsewhere in the project
3. Consider refactoring existing code instead of duplicating
4. Follow the directory structure of similar features

**Refactoring Legacy Code:**
- When touching old code, improve it incrementally
- Add tests before refactoring
- Maintain backward compatibility unless explicitly breaking
- Update related documentation

All new code MUST be tested and MUST NOT break existing tests.

### Local Development & Testing — Cache Isolation

**Always set `APVM_CACHE_DIR` to a throwaway directory when running builds, the
CLI, or tests locally.** APVM persists an artifact cache that defaults to
`~/.apvm/cache`. Running real builds (including exercising the CLI or the
`Apvm.create({})` napi path) otherwise **warms the developer's real cache**,
which is undesirable during development and testing.

- `APVM_CACHE_DIR` (when set, non-empty) overrides the cache directory, taking
  precedence over the config file, the napi `cacheDir`, and the built-in
  default. It is honored by the CLI (including `apvm cache`) and the napi
  bindings. Implemented in `apvm_core::config_io::apply_env_overrides`.
- Example (CLI exercise): `APVM_CACHE_DIR="$(mktemp -d)" apvm build imagify develop ./out`
- The Rust integration tests use their own temp cache dirs (`Config::new(tempdir)`);
  the napi test suite auto-isolates via `__tests__/setup.ts`, which points
  `APVM_CACHE_DIR` at a temp directory for the whole run.
- The core `Apvm` constructors intentionally do NOT read the env var — a library
  caller that passes an explicit `Config` gets exactly that. Apply
  `config_io::apply_env_overrides` yourself if you want the same behavior.

**The same applies to the site inventory: set `APVM_INVENTORY` to a throwaway
file** (default `~/.apvm/inventory.json`) whenever you run `apvm server …` or
the napi `SiteInventory`. The CLI integration tests pass their own path, and
`__tests__/setup.ts` points `APVM_INVENTORY` at a temp file for every test file,
and `APVM_LICENSES` (the stored licenses, default `~/.apvm/licenses.json`) too:
only fake keys in tests.

**And to the license file: set `APVM_LICENSES` to a throwaway file** (default
`~/.apvm/licenses.json`, which holds real keys) on every `apvm` run. It
covers the default license too (`<that file>.default`; `apvm license default`),
which makes a `wp-rocket` build at a terminal deliver a key. The CLI
integration tests' `Sandbox` sets it for each command.

**No test gets this machine's `gh` login** (it can build private code). Core's
unit tests skip the lookup (`git/token.rs`); the CLI's `Sandbox` has a `gh` that
fails and a `GH_HOST` and `GH_CONFIG_DIR` that lead nowhere; `__tests__/setup.ts`
sets the same two and fake tokens. A CLI test with its own `PATH` builds it with
`Sandbox::path_after`.

- Put the env assignments **directly on each command**
  (`APVM_CACHE_DIR=$t/cache APVM_INVENTORY=$t/inv.json APVM_LICENSES=$t/lic.json apvm …`), never behind
  an `&&` chain that can stop before them: in zsh an unmatched glob such as
  `rm -f inv.json*` aborts the line, and the commands that follow then edit
  the real `~/.apvm`.
- Overriding `HOME` also hides the Rust toolchain; keep
  `RUSTUP_HOME`/`CARGO_HOME` pointing at the real ones when you do.

## Project Overview
Automation Plugin Version Manager (APVM) is a Rust-based CLI tool and library for managing multiple versions of WordPress plugins in development and testing environments. It allows developers and QA Engineers to easily build plugins from a specific PR, branch, tag, commit, etc and switch between plugin versions, test compatibility, and automate version management tasks.

## Core Architecture

### Key Architectural Components
- **Core**: The main library which provides most important functionalities like plugin building, version switching and helpers to use other crates in this project. Re-exports `apvm-container` as `apvm_core::container`
- **Builder**: Per plugin module responsible for building plugins from various sources (GitHub PRs, branches, tags, etc). It also says whether and how the plugin is built in a container (`supports_container`, `container_commands`, `container_artifacts`, `private_libraries`: fetched here with the token, which stays outside); core does so for a request with a `ContainerRequest` (`--container` of `apvm build` and `apvm wp install`)
- **CLI**: Command-line interface built using Clap for user interaction
- **Config**: Configuration management using Serde for serialization/deserialization of settings
- **Storage**: Handles local storage of plugin versions and metadata with a specific directory structure
- **Process** (`crates/process`, `apvm-process`): the one way any crate starts a child process (`command`/`spawn`/`output`, and `output_tail`/`feed`/`save` for bounded output and files); a cancelled or timed-out call kills the whole process tree, and `ProcessScope` (re-exported as `apvm_core::ProcessScope`) lets napi kill an env's processes at `process.exit()`. A leaf crate: no `apvm-*` dependencies. `clippy.toml` bans raw tokio spawns everywhere else
- **Container** (`crates/container`, `apvm-container`): what builds in a container need, without knowing plugins — the PHP versions with their pinned images (`Php`), whether apvm itself runs in a container (`inside_container()`), finding Docker or Podman (`Engine`, whose `command()` is the one way to run its program), a container that ends with apvm (`Held`), the images builds run in (`image`: made of pinned images by the scripts in `image/recipe/`, cost told first; never `docker image prune`, which breaks the user's downloads), the one a build runs in (`run::Container`: what runs there may be hostile, so read its module docs before changing an option), what apvm keeps in an engine, told and removed (`upkeep`: `apvm container`; what is apvm's is decided by the clean-ups of `run` and `image`, never a second time), and all its errors with their texts (`Error`; text of others only as `Shown`, which is escaped). Its tests use `tests/support/fake-engine`, never this machine's engine; those with a real one (`tests/*_e2e.rs`, ignored, only on a machine that may lose apvm's images: `APVM_E2E_THROWAWAY=1`) run in CI's job `container` through `tests/e2e/container/ci.sh`, whole builds of real plugins in `container-builds` (`builds.sh` there), and what is slow (costs, many builds, macOS, Windows) weekly and by hand in `container-pins.yml`, which opens an issue when a job fails or a pin is behind; the CLI's integration tests have a `docker` and a `podman` that fail before the system's on `PATH`, and a `DOCKER_HOST`, `CONTAINER_HOST` and `CONTAINERS_CONF` that lead nowhere (`Sandbox`; for vitest `__tests__/setup.ts`). Its only apvm dependency may be the leaf `apvm-process` (a test guards this). `apvm-core` re-exports it and builds in it (`build/container.rs`); a build in a container has a version ending in `+apvm-container` in the cache, which keeps it apart from the system's
- **Sites** (`crates/sites`, `apvm-sites`): remote WordPress plugin management over SSH — the site inventory (`inventory.json`), value allowlists, local zip inspection, typed remote scripts, the transport layer (bounded capture, nonce framing), typed WP-CLI commands and parsers, and the site probe (identity by owner ids) and `Session`. Its only apvm dependency is the leaf `apvm-process` (a test guards this); the CLI (`apvm server`, `apvm site`, `apvm group`), napi (`SiteInventory`) and core use it. Design and phase plan: `docs/plans/site-deployment.md`

### NAPI Generated Artifacts

The napi crate's `.node` binaries, `index.js`, and `.d.ts` files are build outputs, not source — they are generated by the CI/GitHub Actions workflow, never by hand or locally. Do not create, edit, or regenerate them yourself. (The scenario in which these files are created/generated/changed when building the napi project is expected to happen, what you should not do is to commit them or edit them manually.)

## APVM CLI Skill Maintenance

`.claude/skills/apvm-cli/SKILL.md` (plus `references/git-refs.md`, `references/json.md` and `references/sites.md`) mirrors the CLI surface and **must be updated in the same change as the code** whenever any of the following change:

- A subcommand is added/removed/renamed: `build`, `list`, `info`, `cache` (+ its `info|clean|gc|verify|repair|clear` sub-commands), `config` (+ `get|set|unset|path`), `container` (+ `status|clean`), `license` (+ `add|edit|list|show|remove|default`), `server` (+ `defaults|add|edit|list|show|remove|test`), `site` (+ `add|edit|list|show|remove|test|unlock`), `group` (+ `add|edit|list|show|remove`), `wp` (+ `list|status|is-installed|is-active|install|activate|deactivate|uninstall|reset|delete|ownership|run`), `skill` (+ `install|uninstall`), `update`, `uninstall`.
- An argument/flag is added/removed/renamed (e.g., `--ver`/`-v`, `--variants`, `--no-cache`, `--warm-cache`, `build`'s `--trust-fork`/`--repo`/`--uncommitted`/`--from-repo`/`--license`/`--no-license`/`--container`/`--no-container`/`--timeout`/`--step-timeout`, `--older-than`, `--project`, `--dry-run` (also `container clean`'s), `--builds`, `--releases`, `--checksum`, `-y`/`--yes`, `-g`/`--global`, `skill`'s `--target` (`all`/`claude`/`agents`), `license`'s `--email`/`--key-stdin`/`--replace` (`add`), `--email`/`--name`/`--new-key`/`--key-stdin` (`edit`), `--unset` (`default`) and `-y` (`remove`), the global `--verbose` and `--json` (`wp`, `server`, `site` and `group` declare `--json` too: same flag), and for `server`: `--cascade`, `--unset <FIELD>` (its accepted fields), the SSH flags `--user`/`--port`/`--key`/`--connect-timeout`/`--jump`/`--known-hosts`/`--ssh-config`/`--multiplex`/`--no-multiplex`, `--ssh-binary`, `--host`/`--name`/`--notes`, `--no-test`/`--trust-new-host-key` (`add`, `test`); for `site`: `--server`, `--path`, `--url`, `--wp-cli`, `--run-as`, `--owner`, `--ownership`, `--plugins-dir`, `--allow-root`, `--tmp-dir`, `--timeout`, `--wp-user`, `--no-wp-user`, `--unset <FIELD>` (its accepted fields), `--group`, `--name`/`--notes`, and `list`'s `--server`/`--group` filters, `--no-test`/`--trust-new-host-key` (`add`, `test`), `test`'s `-s`/`--site`/`-g`/`--group`/`--server`/`--all-sites`/`-j`/`--jobs`; for `group`: the `add` sites (`<SITE>…`), `--add`, `--remove`, `--notes`, `--unset notes`; for `wp`: the targets `-s`/`--site`, `-g`/`--group`, `--server`, `--all-sites`, `-j`/`--jobs`, `list`'s `<SLUG>…`, `--project`, `--status`, `status`'s PLUGINS (`<SLUG>…`, `--project`, `--all`, `--exclude`) and `--expect`/`--version`/`--variant`/`--ownership`, `is-installed`/`is-active`'s `<SLUG>…`, `--quiet`, `--network` (`is-active`), `install`'s SOURCES (`--zip`; a build's `<PLUGIN> <GIT_REF>`, `--variants`, `-v`/`--ver`, `--no-cache`, `--license`, `--no-license`, `--container`, `--no-container`, `--trust-fork`, `--repo`, `--uncommitted`, `--from-repo`, `--build-timeout`, `--build-step-timeout`) and `activate`/`deactivate`/`uninstall`/`reset`/`delete`/`ownership`'s PLUGINS and RUN flags (`--dry-run`, `-y`/`--yes`, `-j`/`--jobs`, `--lock-wait`), `activate`'s `--network`/`--keep-siblings`/`--no-health-check`, `deactivate`'s `--no-load`, `install`/`uninstall`/`reset`/`delete`'s `--allow-file-mods`, `reset`'s `--activate`/`--keep-siblings`, `ownership`'s `--fix`, `install`'s `--if-installed`, `--force`, `--activate`/`--network`/`--keep-siblings`, `--no-health-check`, `run`'s `--timeout`, `-y`/`--yes`, `-j`/`--jobs`, `--lock-wait` and trailing `-- <WP-CLI ARGS>…`; `site unlock`'s `-y`).
- Behavior, defaults, error messages, sanitization, or output format of any command change (e.g., cache `info` layout, `container` output (status, what `clean` removes and why something stays), the line of `uninstall` about build images, build `Source:` summary, `Reference:` line, its `(fork: …)` part and `(local: …)`/`(repo: …)` suffixes, the warning about the system's PHP (`php_differs`), the advice to use a container and when it is given (`container_advice`), what a build in a container tells (`Container:` line, the image's cost, the note inside a container, the warning of a config file that `wp install` cannot read (`config_unreadable`), its errors and the `--no-container` line, which code of others never gets), the code-trust prompts (fork, `--repo`, `--from-repo`; on the system and in a container), the time-limit errors and an install's `advice:` lines, `--license` of `build` and `wp install` (zip name, `License:` lines, the warning not to share it, the `Source` line's `; license …` and `; in a container…`, what refusals next to it or `--no-license` never repeat), when the default license counts and the notes about it (`build`, `wp install`), config masking rules, `license` output, questions and what its errors never repeat, `skill install` source-resolution order or destination paths, `server`/`site`/`group`/`wp` output, any `--json` document, notice kind or code (`references/json.md`), `wp status`/`is-*` exit codes (0 met, 1 not met, 3 undetermined), `wp install|activate|deactivate|uninstall|reset|delete|ownership` plan/result text (`install`'s `Packages` list, its build's `Source` line and `apvm build`-style summary, `build_failed`, `not_approved`), the ownership lines (`found:`/`warn:`/`run as root:`/`precaution:`), `wp run` passthrough/blocks and exit codes (one site: WP-CLI's status, 255 not run or not seen to end; several: 0/1), its refused arguments and read-only list, confirmation reasons (re-asked when binding adds one), the `recover:` and `unlock:` hints, `site unlock` text, the `wp` run log (`~/.apvm/logs/sites`; its `build:` line suffixes ` approval …`/` local '…'`/` repo '…'`/` build-timeout …`/` build-step-timeout …`/` license '…'`/` container …`, `build started`, `build approved: commit <sha7>`, `advice: …` of the system's PHP and of a container, its `failed: <code>: <message>`, `dry run: nothing changed` or `declined: nothing changed` end and the `Log: <path>` line of a run that fails before its report), inventory error codes and remedies, the relative-path warning).
- A new env var is introduced (`APVM_CACHE_DIR`, `APVM_INVENTORY`, `APVM_LICENSES`, `GITHUB_TOKEN`, `GH_TOKEN`, `RUST_LOG`, `NO_COLOR`, `APVM_NO_UPDATE_CHECK`, …) or an existing one's precedence/scope changes.
- A new plugin or a plugin's `version_requirement` / `default_variants` / tool dependencies change (see the plugin-specific quick-reference table).
- A new `ConfigKey` is added in `crates/config` (currently `token`, `cache-dir`, `cache`, `container`, `container-engine`).
- Project versioning changes (e.g., `3.0.0` → `3.1.0`) or a new release is cut.

Source of truth is always the binary itself: re-run `apvm <command> --help` (or read `crates/cli/src/commands/*.rs` + `crates/cli/README.md`) and reconcile the skill against it. Note the skill's `name` is `apvm-cli` (project-scoped, lives under `.claude/skills/`).

The skill files are **embedded into the CLI binary at compile time** (`crates/cli/src/commands/skill/embedded.rs`, used by `apvm skill install`). When a file is added to or removed from `.claude/skills/apvm-cli/`, update the `SKILL_FILES` list there — the `embedded_list_matches_repo_directory` unit test fails otherwise — and the `SKILL_FILES` list of `crates/cli/tests/cli_lifecycle.rs` (which checks every installed file). Content-only edits need no action. A companion test also requires `SKILL.md` to mention the current crate version, so version bumps force the skill's version line to be updated.
