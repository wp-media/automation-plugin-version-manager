# `--json` for every command

Status: **decided** (2026-12-24). Target **3.6.0**, together with [build-cancel-and-hardening](build-cancel-and-hardening.md) ("BC" below). Line numbers: `develop` at `d842e0b`; paths without a prefix are under `crates/cli/src/`. Audited 2026-12-24; every finding was reproduced or read in the code before it was applied.

## TL;DR

- Today 21 of 49 runnable commands (counting bare `config`) take `--json`. 28 do not: `build`, `list`, `info`, all of `cache`, `config` and `skill`, `update`, `uninstall`, and the ones that change `server`/`site`/`group`. Argument errors, `--help`, `--version` and bare `apvm` have no JSON at all.
- `--json` becomes a **global flag**, like `--verbose`. Tried on a copy of the repo: it works before and after the subcommand, and `wp run -- <args>` is unaffected.
- **Contract:** with `--json`, stdout holds exactly one JSON document, on success and on failure, in the existing schema-1 format. Progress, questions, warnings and `Error:` stay on stderr. Exit codes stay the same, except D6 and D11.
- Warnings and hints also go into one optional key, `notices`, the same for every command. What has no JSON form is one short rule (D16).
- **Default output does not change by a byte.** One exception: with no home directory, a clean error (exit 1; status queries 2, one-site `wp run` 255) replaces today's panic (exit 101).
- **Guarantee:** the compiler refuses a new command without a JSON path, and a test runs the real binary: one successful JSON run per command, found by walking the command tree.
- No new dependency. 26 small phases, up to 3 workers in parallel, no file shared between lanes of a wave.

## 1. Inventory

### 1.1 Without JSON today

"Prints" lists every kind of output. Exit is 0 unless noted; every command can also exit 1 with `Error: …` on stderr (`main.rs:157-161`), and 2 on argument errors.

| Command | Prints (→ stdout unless noted) | Source |
|---|---|---|
| `build` | stderr: ignored `--ver`, ignored `--variants`, ignored output directory. Header (plugin, version, variants, output). `Reference:` line. stderr: spinner or `--verbose` lines, build warnings, `Build failed:`. stderr: trust question. Summary | `commands/build.rs:371-390`, `397-424`, `538`, `677-774`, `786-811`; question `build/approval.rs:115` |
| `build --warm-cache` | as above, with the `Cache warmed` summary | `commands/build.rs:617-633` |
| `list` | plugins; `No plugins registered.` | `commands/list.rs:10` |
| `info` | plugin, version rule, variants, family, tools | `commands/info.rs:25` |
| `cache info` | usage; `Cache is empty …` (any `cache` command without a cache) | `commands/cache.rs:171`, `302`, `310` |
| `cache clean` | removed / would remove; stderr: directories not removed | `180`, `354`, `384` |
| `cache gc` | five counters; stderr: items left in place | `200`, `397`, `423` |
| `cache verify` | no issues; else issues and remedies on **stderr**, exit 1 | `217`, `433`, `452` |
| `cache repair` | recovered / rebuilt / healthy, counters | `244`, `488` |
| `cache clear` | stderr question; `Aborted. Nothing was removed.` (exit 0); cleared; stderr: failures | `256`, `373` |
| `config` | every setting and its source, file path; token masked | `commands/config.rs:74` |
| `config get` | value, `(default)` if unset; token masked | `106` |
| `config set` | stderr: unknown token prefix; `Set …`, masked | `129` |
| `config unset` | already unset / reverted / file removed | `164` |
| `config path` | path, exists or not | `211` |
| `server add` | test report, stderr question if it failed, stderr relative-path warning, `Added …` | `commands/server.rs:503`, `539`, `820`; `remote.rs:265` |
| `server edit` | changed fields / unchanged; stderr relative-path warning | `636`, `806` |
| `server remove` | stderr question, `Aborted. Nothing changed.`, removed + sites + groups | `682`, `779` |
| `site add` | as `server add`, plus groups joined, `mirror-root` warning | `commands/site.rs:452`, `507`, `485` |
| `site edit` | changed / unchanged, groups joined, warning | `602`, `632` |
| `site remove` | as `server remove` | `901`, `970` |
| `site unlock` | no lock / locked by / removed / already gone / aborted; changed or not ours: exit 1 | `site/unlock.rs:193`, `239` |
| `group add\|edit\|remove` | record summary; members added/removed; question | `commands/group.rs:215`, `248`, `439` |
| `skill install\|uninstall` | all on **stderr**: scope, embedded files (`--verbose`), outside-git warning, one line per target, hint; exit 1 if any target failed | `commands/skill/mod.rs:205`, `291` |
| `update` | all on **stderr**: check, versions, already latest, download, checksum, updated, skill refresh/skip/hint | `commands/update.rs:302-459`, `482`, `611`, `632` |
| `uninstall` | all on **stderr**: plan, question, cancelled, skills removed or not, binary and directory removed, notes | `commands/uninstall.rs:362-466` |
| `--version`, `--help`, `help <cmd>` | clap text | `main.rs:141` (`Cli::parse()`) |
| bare `apvm`, `apvm cache`, `apvm wp`, … | help on stderr, exit 2 | same |
| argument errors, all 49 commands | clap text on stderr, exit 2 | same |
| runtime cannot start | stderr, exit 1 | `main.rs:124` |

### 1.2 With JSON today

`server defaults|list|show|test`, `site list|show|test`, `group list|show`, `wp list|status|is-installed|is-active|install|activate|deactivate|uninstall|reset|delete|ownership|run` (checked with `--help` on each command).

What they print as text or on stderr that their document **lacks**:

| # | Gap | Source | Fixed in |
|---|---|---|---|
| G1 | Argument errors print no document | `main.rs:141` | J1.3 |
| G2 | `wp …`: an error from the plugin hints reaches `main` without a document | `main.rs:352` | J1.2A |
| G3 | `server defaults --json` with a change: no list of changed fields; relative-path warning only on stderr | `commands/server.rs:476-479` | J4.2, J1.1A |
| G4 | `wp install --json`: the `Packages` list is not shown; the build summary is only on stderr | `wp/install.rs:504`, `wp/install/build.rs:292` | J6 |
| G5 | Warning "inventory is from a newer apvm, read-only" | `commands/inventory.rs:726` | J1.1A |
| G6 | A run that fails before its report names its log only on stderr | `wp/lifecycle.rs:453` | J1.1B |
| G7 | "cannot start the run log", "the run log is incomplete" (the document only says `log: null`) | `wp/list.rs:243`, `267` | J1.1B |
| G8 | `wp install --ver` ignored by the plugin | `wp/install.rs:487` | J1.1B |

### 1.3 Outside any command

- **Update notice** (`update_check.rs:295`, `345`): stderr, only when stderr is a terminal, so it can never enter the JSON (D10).
- **`RUST_LOG`** logs: stderr (`main.rs:405`).
- **Closed stdout:** `println!` commands exit 141 (`broken_pipe.rs:33`). `Console` commands ignore write errors and keep the command's own status. Observed: `server list --json | true` exits 0, `list | true` exits 141.
- **Closed stderr:** `eprintln!` panics too. Observed with the reader gone: `config set token <odd token>` (nothing saved), `skill install|uninstall`, `update`, `uninstall`, `build` with an ignored flag or `--verbose` all exit 141 with no result. A reader that leaves later stops the command half way.
- **No home directory** (no `HOME`, no passwd entry): every command panics at `defaults.rs:22`, exit 101 (reproduced in a user namespace).

## 2. Existing conventions (reused)

| Convention | Where |
|---|---|
| `json_document(&body)`: `"schema": 1` first, pretty-printed, trailing newline | `commands/inventory.rs:748` |
| Failure: `{"schema":1,"error":{"code","message","problems":[{"location","message"}]}}` on stdout, `Error: …` still on stderr | `Failure::to_json` `:233`, `print_json_failure` `:703` |
| A command that prints a report of its own failures (`"ok": false`) gets no second document | `Failure::reported` `:203` |
| Declined question: `{"operation","aborted":true,"ok":true}`, exit 0, `Aborted…` on stderr | `wp/run/output.rs:428`, `wp/lifecycle.rs:667` |
| No terminal and no `-y`: `confirmation_required`, exit 1 | `confirm_change` `:675` |
| Codes: `apvm_sites::Code`, `apvm_core::deploy::error_code` (shared with napi) | `core/src/deploy.rs:190` |
| Paths as `path.display().to_string()` | `wp/lifecycle/json.rs:90` |
| Whole commands tested through an injected `Console` (`Recorder`) | `commands/inventory.rs:848` |

**Inconsistencies found.** Existing documents only gain fields; nothing is renamed or removed in schema 1.

| # | Inconsistency | New documents use |
|---|---|---|
| I1 | `warnings` holds strings (`site test`, `wp list`, `wp status`) or `{kind, message}` (lifecycle, `wp run`) | `notices` (§4); the old arrays keep their shape |
| I2 | `ok` exists only where part of the work can fail | the same rule |
| I3 | `message` is documented as one line; core errors can have several (`PrivateRepoNoToken`) | documented as "may contain newlines" |
| I4 | `core_code` returns `build_failed` for every unknown core error, wrong for cache/config/skill/update | a fallback code per command (D4) |
| I5 | `cache clear` and `uninstall` accept a piped `y`; inventory commands refuse without a terminal | D6 |

## 3. Decisions

| # | Topic | Decision | Why |
|---|---|---|---|
| D1 | Flag | `json: bool` with `#[arg(long, global = true)]` on `Cli`. The existing per-command `json` fields **stay**, and `server`/`site`/`group` get the same field on their other commands. | Verified with clap 4.6.10: same id, so the value reaches the inner field from any position, and `debug_assert` passes. A global flag cannot satisfy the "at least one change" group of `server edit`. Removing the old fields would touch about 20 files for nothing. |
| D2 | `wp run` | Nothing to do. | Verified: `wp run -s x -- plugin list --json` → apvm's flag is off; `--json` before `--` → on. |
| D3 | Conflict with `--quiet` | Refused after parsing, with clap's own error, a document and exit 2. | Verified trap: `apvm --json wp is-active … --quiet` **bypasses** `conflicts_with`. |
| D4 | Codes | New `Failure` variant `Command { error: apvm_core::Error, fallback }`. `Display` = the core error unchanged. Code = `core_code`, except that `build_failed` becomes `fallback`, and a storage `InvalidInput` becomes `invalid_input`. Fallbacks: `build_failed`, `cache_failed`, `config_failed`, `skill_failed`, `update_failed`, `uninstall_failed`. Also new: `cache_damaged` (verify found issues) and `skill_failed` for a failed target: internal only, as those runs print their own document, without `error`. BC adds `build_timed_out`, which passes through. | `deploy::error_code` is shared with napi and installs: changing it would change their codes. |
| D5 | Argument errors | `Cli::try_parse()`. If `--json` occurs in the raw arguments before the first `--`: print an `invalid_input` document on stdout, clap's text on stderr as now, exit 2. | clap fails before giving us the flag. |
| D6 | Questions | With `--json`: ask on stderr as today, only when stdin and stderr are terminals (J4.6); declined → `aborted` document, exit 0; no terminal and no `-y` → `confirmation_required`, exit 1. This applies to `cache clear --json` and `uninstall --json` too, where text mode keeps reading a piped answer. | One rule for all JSON users; destructive commands fail closed. |
| D7 | Trust question of `build` | Same as `wp install --json` today: asked only if stdin **and** stderr are terminals, else `not_approved`. | Existing rule. |
| D8 | Build progress | One final document; progress stays on stderr. No event stream. | What `wp install --json` does. An event stream (NDJSON) would be a second contract; it can come later behind its own flag. |
| D9 | `update`, `uninstall` | Print the document last. The running process survives the replacement or deletion of its file, and everything it needs is in memory. A failed skill refresh is reported in the document, exit 0 as today. | Existing behavior. The new binary is still called as `skill install --global --target …` (frozen contract), without `--json`. |
| D10 | Update notice | Unchanged: stderr, terminal only. The one deliberate output without a JSON form; no `update --check` in 3.6.0. | Cannot corrupt stdout; an existing test requires it with `--json` (`main.rs:477`). |
| D11 | Closed pipe | With `--json`, writes to stdout and stderr are best effort: the exit status is the command's outcome, never 141. **Text mode keeps 141.** | A script must learn the outcome. For text, `status_output_to_a_closed_stderr_ends_quietly_with_the_sigpipe_status` pins 141 on purpose. |
| D12 | Secrets | A stored token is always masked, with `"masked": true`; no way to print it. On stdout, no document repeats a value typed to `config` in an **error**, whatever its position: fixed messages (J1.3, J2.1). The same for an unreadable config file, whose parser quotes the bad value. stderr keeps today's text. | Reproduced on `config get\|unset token X`, `config X`, `config set\|get\|unset X`, `config set cache X` (repeated in lower case), and `{"cache_enabled": "X"}` in the file. Logs of stdout should not hold a token. |
| D13 | Paths not in UTF-8 | `path.display().to_string()`: bad bytes become `U+FFFD`. **Never** hand a `Path` to serde. | Serializing a non-UTF-8 `Path` is an error, after the work is done. Existing convention. A non-UTF-8 text argument is an argument error (D5). |
| D14 | Text mode | JSON has its own entry point (`reply`, D15); existing `execute` functions keep their signature and output. | Existing unit tests call them; easy to review. |
| D15 | Who prints | `main` has one `match` over `Commands`, without `_`, for JSON. Each arm gives `Result<Reply, Failure>`: `Reply::Document { text, outcome }` (new commands) or `Reply::Printed(outcome)` (`server`, `site`, `group`, `wp`, which print their own). `main` prints the document, or the failure's, in one place. | A command added later does not compile without a JSON path. Exactly one document. |
| D16 | What has no field | Only: colors, blank lines, headings; progress (spinner, `Downloading…`, `--verbose` commands and their output); a question and the plan shown before it; sentences that repeat a field (such as the OPcache note = `files_changed`); D10. Everything else is a field or a notice. | One rule to review against. |
| D17 | Partial results | A command that fails after telling or changing something prints its normal document with `ok: false` and the cause: in `error` (`update`, `uninstall`), in each target's `error` (`skill`), or an error document with notices (`build`, `site unlock`; `wp install` adds the finished `build`). | Reproducible today only by reading stderr: skills already removed, versions and hashes, the resolved reference. |
| D18 | Raw text | Names, versions, paths and `wp run` output are raw. Escaped, and possibly cut, as the libraries give them: sentences (`message`, `reference.description`, `holder`, a step's `text`) and excerpts of a site's output (`failure.stderr`, `php_notices`, ownership `entries`, the paths in `login`). The `file` of a package warning, escaped until now, becomes raw (J6). | JSON escapes already; the exceptions are existing text. |

**`--help`/`--version`:** `--help --json` and `--json help <cmd>` → help document; `--version --json` → version document. `help <cmd> --json` is refused by clap ("unrecognized subcommand '--json'"): it gives an error document. Documented.

**Limits, documented:** a panic (a bug, exit 101) or a signal gives no document. `apvm <secret>` with no command repeats the secret, as `config` is not involved. `config set cache-dir <secret>` shows it, as it is a valid path. A `wp` change that ends before its report (`confirmation_required`, aborted, `build_failed`, `not_approved`) does not hold the plan: `--dry-run --json` gives it. It does hold a build that finished (`build`).

## 4. Documents (the contract)

Every document starts with `"schema": 1`. `null` = not applicable; new documents always have every key, unless said below; the existing `wp` documents omit some and inventory records their unset fields, so readers treat a missing key as `null`. `Note` = `{"kind","message"}`; `Error` = `{"code","message","problems"}`.

**Any** document, success, failure or aborted, may end with `notices: [Note]`, present only when there is something to say, so today's documents do not change otherwise. Kinds: `version_ignored`, `variants_ignored`, `output_ignored`, `build` (a builder's warning), `reference` (resolved, but no build finished; the text is the exact `Reference:` line without its label, with its `(local: …)`/`(repo: …)` suffix), `unknown_token_prefix`, `relative_path`, `mirror_root_deprecated`, `saved_untested`, `host_key_trusted` (`add` ended in an `error` document, which has no `test`), `inventory_read_only`, `lock_holder`, `run_log` (path of a run that failed before its report), `run_log_unavailable`, `run_log_incomplete`, `outside_git`, `config_exposed` (other users may read the stored token), `targets`, `package_symlinks`, `package_several_plugin_files`, `package_ambiguous_variant`, `hint` (what to do next). A `wp` report holds its warnings in `warnings`; `version_ignored`, `targets` and `package_*` are notices only without a report.

```text
error        {error: {code, message, problems: [{location, message}]}}
aborted      {operation, aborted: true, ok: true}      operation: "cache clear" | "server remove" | "site unlock" | "uninstall" | …
             wp commands, as today: the bare name ("install", "run"), and dry_run: false except for run
             error and aborted of wp install: + build, only when the build finished
--version    {name: "apvm", version, authors: str}
--help       {help: {command: "apvm cache", requires_subcommand, subcommands: [name], text}}

list         {plugins: [{name, owner, repo, private}]}
info         {plugin: {name, repo_url, owner, repo, default_branch, private, slugs: []},
              version: {requirement: "required"|"embedded"|"optional", default},
              variants: [{id, name, description, default: bool, slug, marker: {path, needle}|null}],
              family: {conflicts_when_active, shared_data}|null,
              tools: [{name, required, install_commands: []}]}

config       {config_file, exists, settings: [Setting]}
  Setting    {key, value: str|null, source: "file"|"default", masked: bool}     value = text as `config get`; null: token not set; masked: true only when value is a masked token
config get   Setting's fields
config set   Setting's fields
config unset Setting's fields (the default) + {was_set, config_file_removed}
config path  {config_file, exists}

cache info   {cache_dir, report: {total_bytes, builds_bytes, releases_bytes, build_count, release_count, file_count,
                database_bytes, oldest_build, newest_build (RFC 3339|null), projects: [{project, builds_bytes,
                releases_bytes, build_count, release_count}]}|null}            null = no cache yet, for every cache command
cache clean, cache clear
             {cache_dir, report: {dry_run, builds_deleted, releases_deleted, bytes_freed, failures: [str]}|null}
cache gc     {cache_dir, report: {stale_build_rows, stale_release_rows, orphan_dirs_removed, orphan_bytes_removed,
                stale_temp_files_removed, damaged_artifacts, damaged_bytes_removed, failures: [str]}|null}
cache verify {ok, cache_dir, check: "size"|"checksum", issues: [{project, filename, path,
                problem: {kind: "missing"|"size_mismatch"|"checksum_mismatch"|"unreadable"|"invalid_record",
                          expected, actual, details}}]|null, remedies: [str]}
             expected, actual: numbers (size), SHA-256 text (checksum), else null; details: text for the last two, else null
cache repair {cache_dir, report: {outcome: "healthy"|"rebuilt"|"recovered", quarantined_database, builds_adopted,
                artifacts_adopted, entries_skipped, orphan_release_dirs}|null}

build        {operation: "build"|"warm_cache", plugin,
              reference: {input, kind: "pull_request"|"branch"|"tag"|"commit"|"release", value: str (also a PR number), description,
                          fork: {head_repo, head_label, trusted_owner}|null},
              commit, commit_short (null for a release: core has `release-<tag>`, `<tag>`), branch, version,
              version_override: {file, from, to, sites: []}|null (null too when served from the cache),
              variants: [id] (those delivered: `variants_built`), output_dir (null when warming),
              artifacts: [{variant, filename, path, size, origin: "built"|"cache"|"downloaded"}],
              local: {repo_dir, uncommitted}|null, from_repo}
             input: `ResolvedRef::input`, i.e. after `normalize_ref`; description: `detailed_description()`

server add   {ok, added, server: <record as in `server show`>, test: <item of `server test`>|null}
server edit  {changed: [field], server}
server remove {removed: {server: id, sites: [id], groups: [id]}}
server defaults (existing) + {changed: [field]} after a change
site add     {ok, added, site, joined: [group], test: <item of `site test`>|null}
site edit    {changed: [field], site, joined}
site remove  {removed: {site: id, groups: [id]}}
site unlock  {ok, site: id, outcome: "no_lock"|"removed"|"already_gone"|"changed"|"not_ours", holder: str|null}
group add    {group}
group edit   {changed: [field], added: [id], removed: [id], group}
group remove {removed: {group: id, sites: [id]}}                 sites: those it listed (they stay)
             changed: names as `--unset` (`TableField::name`), then `groups` (site), `sites` first (group)
             add not saved: the record asked for; joined, and its groups or sites: []
             unlock: holder is the lock shown (no_lock: null; changed, and not_ours after a replacement: the entry there now,
                     null if unread, the one shown in lock_holder)

skill install   {ok, scope: "project"|"global", version, files: [{path, bytes}],
                 targets: [{target: "claude"|"agents", path, outcome: "installed"|"failed", error: str|null}]}
skill uninstall {ok, scope, targets: [… outcome: "removed"|"not_installed"|"failed" …]}
update       {ok, current, latest, updated, artifact, bytes, sha256: {expected, actual}|null,
              skill: {refreshed: [{target, path}], skipped: [{target, path, reason}], error}|null, error: Error|null}
                                                  null when not reached; before the versions are known: error document
             skill after an update: an object, empty lists when none is installed; refresh failed: refreshed [], error = the reason, the command in a hint
uninstall    {ok, version, binary, bin_dir_removed: bool, config_dir_kept: path,
              skills: [{targets: [..], path, outcome: "removed"|"not_installed"|"failed", error}], error: Error|null}
wp install   (existing) + {packages: [{plugin, variant, variant_known, version, file, source: "zip"|"build"}],
              source: {plugin, variants: [id], input, version, cache: "when_possible"|"bypassed"|"never",
                       local: {repo_dir, uncommitted}|null, from_repo}|null,
              build: <fields of `build` above, without operation and output_dir; each artifact's path is null: the zips are temporary>|null}
             packages' file: the --zip path; a built zip's file name, null when not built; variant_known: false for an unknown variant (text: `?`), null without variants (variant: null in both)
             source: the arguments, as the text's `Source` line; null with --zip only; version: --ver; cache: bypassed = --no-cache, never = --repo, --from-repo
```

## 5. How "every single output" is guaranteed

Two layers:

- **Compile time:** the `match` of D15, and one like it inside each command group, have no `_`.
- **Test time:** the integration test binary `crates/cli/tests/cli_json/` runs the real `apvm`:

1. **Walk:** start at `apvm --help --json`, follow `subcommands` (skip `help`). No list to maintain by hand.
2. **Coverage:** each command that can run has one `Row` in its group's file, or the test fails, naming it. Its `Proof`:
   - `Runs(&[Sample { case, setup, args, exit }])`: real runs, at least one of them with exit 0. Each prints `samples/<command>[--<case>].json`, compared as text, so a renamed, moved or lost field fails. What changes from run to run or by machine is a name in the file (`<HOME>`, `<TIME>`, `<UID>`; `scene.rs`, `volatile.rs`). A document with a GitHub token (the masked form is fine), the repository's path or the real home is refused, never compared or written (`private.rs`). The files are written only by `APVM_WRITE_JSON_SAMPLES=1 cargo test -p apvm --test cli_json`, which then fails.
   - `Exempt { test, why }`: names the unit test that covers its document (it must exist). Only `update` (needs GitHub).
   - `Pending { args }`: temporary, and checked: the command must still refuse `--json` with `not_yet`. From version 3.6.0 on, any one left fails `a_release_has_nothing_pending`; J7 deletes the variant.
   - `MISSING_FIELDS` (`proof.rs`), temporary too: the fields of `json.md` that a document shown by `Runs` still lacks (`wp install`, `server defaults`). The same gate checks it, and a sample fails when a listed field appears.
3. **Every sample runs twice,** each time from a fresh `setup`: `--json` after the command, then before it and with stderr closed. Both times: the declared exit code, which agrees with `error` and `ok`; stdout is **exactly one** document, laid out as `json_document` does; `schema` is 1 and first; `notices` last, and only when there are any; no **decoded** string holds an ESC character (the raw text never does: JSON writes it as `\u001b`).
4. **Every command, automatically:** `<cmd> --json --no-such-flag` → one `invalid_input` document, exit 2. `<cmd> --help --json` → one help document, exit 0.
5. **Text unchanged:** all existing text tests pass unedited, except the six listed in J1.2A.

How samples succeed without a network: `server test`, `site test` and `wp` on the fake ssh and WordPress of `tests/cli_remote.rs` (`Lab`, J0.3); `uninstall` on `installed_copy()`; `build` as in J3.

Limit: a new *line of text* in an existing command cannot be detected automatically. The `CLAUDE.md` rule of J1.4 covers it in review.

## 6. Phases

**Stack:** Rust 1.97+ (edition 2024); locked: clap 4.6.10, serde 1.0.230, serde_json 1.0.157, tokio 1.54.1, tempfile 3.27.0. Nothing to add.

**Every phase:** tests in the same change; full validation suite of `CLAUDE.md`; `APVM_CACHE_DIR=… APVM_INVENTORY=…` directly on every `apvm` command; doc comments on every function. Only edit the files listed; each command group's samples live in its own `tests/cli_json/<group>.rs`.

**Docs:** `references/json.md`, `SKILL.md`, CLI README and `CLAUDE.md` are edited only by J1.4 and J7 (and BC's phases). J1.4 writes the whole contract up front. A phase that must differ from §4 does not edit docs: it says so in its report, and the supervisor corrects `json.md` in one commit when the wave is merged.

| Phase | Goal | Size | Difficulty | Depends | Parallel with |
|---|---|---|---|---|---|
| J0.1 | One function writes stderr lines | S | easy | none | J0.3, J1.1A, J1.1B, J1.4 |
| J0.2 | No panic without a home directory | XS | easy | J0.1 | J0.3, J1.1A, J1.1B, J1.4 |
| J0.3 | Share the fake server of the tests | XS | easy | none | all but J1.5 |
| J0.4 | A malformed token is an error, not a panic | XS | easy | none | all |
| J1.1A | Notices: mechanism, `server`/`site`/`group` | S | medium | none | J0.1–J0.3, J1.4 |
| J1.1B | Notices: `wp` | S | medium | J1.1A | J0.1–J0.3, J1.4 |
| J1.1C | Notices: hints on how to fix a problem | S | medium | J1.1B | J0.1–J0.3, J1.4 |
| J1.2A | Global flag and dispatch, with `list` | M | medium | J0.2, J1.1C | J0.3, J1.4 |
| J1.2B | Entry point in each module | XS | easy | J1.2A | J0.3, J1.4 |
| J1.3 | Argument errors, help, version | S | medium | J1.2B | J0.3, J1.4 |
| J1.4 | Documented contract | S | easy | none | all but J7 |
| J1.5 | Coverage test | M | medium | J0.3, J1.3 | J1.4, J4.1 |
| J2.1 | `config` | S | easy | J1.5 | J2.2–J6 |
| J2.2 | `cache` | S | medium | J1.5 | J2.1–J6 |
| J2.3 | `info` | XS | easy | J1.5 | J2.1–J6 |
| J3 | `build` | M | medium | J1.5, BC P2.3 | J2.1–J5.3 |
| J4.1 | Shared inventory helpers | XS | medium | J1.2A | J1.4, J1.5, J2.1–J3, J5.1–J6 |
| J4.2 | `server` | S | medium | J1.5, J4.1 | J2.1–J6 |
| J4.3 | `site` | S | medium | J1.5, J4.1 | J2.1–J6 but J4.4 |
| J4.4 | `site unlock` | XS | easy | J4.3 | J2.1–J6 but J4.3 |
| J4.5 | `group` | XS | easy | J1.5, J4.1 | J2.1–J6 |
| J5.1 | `skill` | S | easy | J1.5 | J2.1–J6 |
| J5.2 | `update` | S | medium | J1.5 | J2.1–J6 |
| J5.3 | `uninstall` | S | medium | J1.5 | J2.1–J6 |
| J6 | `wp install` packages and build | S | medium | J3 | J2.1–J5.3 |
| J7 | Close the gate, final docs | S | easy | J0.1–J6 | none |

"Parallel" ranges mean the phases in them whose own dependencies are met. With BC: J0.1, J1.2B and J3 share `commands/build.rs` with P2.3; J1.4 and J7 share docs with P1.2, P2.2B and P2.3; J0.2 and J1.2A–J1.3 share `main.rs` with P1.4. Release is BC P3, which then also depends on J7.

**Waves** (3 lanes = 3 worktrees; phases of a lane run one after the other, each merged to `develop` with green CI; no file is edited in two lanes of a wave):

| Wave | Lane 1 | Lane 2 | Lane 3 |
|---|---|---|---|
| 1 | J0.1 → J0.2 → BC P1.4 | J1.1A → J1.1B → J1.1C | BC P1.1 → P1.2 → P1.3 → P1.5 → P1.6 |
| 2 | J1.2A → J1.2B → J1.3 → J1.5 | J0.3 → J0.4 → J1.4 | BC P2.1A → P2.1B → P2.1C → P2.2A |
| 3 | J4.1 → J4.2 | J2.1 → J2.2 | BC P2.2B → P2.3 → J3 |
| 4 | J4.3 → J4.4 → J4.5 | J6 → J2.3 | BC P2.4 → P2.5A → P2.5B |
| 5 | J5.1 | J5.2 | J5.3 |
| 6 | J7 → BC P3 | | |

J1.5 starts once J0.3 is merged. Rule if the order changes: one lane at a time on `commands/build.rs`, `main.rs` and each docs file.

### J0.1 — One function writes stderr lines
- **Files:** `status.rs`, `main.rs`, `update_check.rs`, `commands/{build,config,update,uninstall}.rs`, `commands/skill/mod.rs`.
- **Do:** add `status::print_line(text: &str)`, which does `eprintln!("{text}")`, and use it for the 31 `eprintln!`/`eprint!` of non-test code (mechanical; `clippy::print_stderr` lists them). The update notice (`eprint!`, no added newline) becomes a best-effort `write_all` instead, as it comes after the result. Then `#![cfg_attr(not(test), deny(clippy::print_stderr))]` in `main.rs`, with an `#[expect]` on `print_line`, so no new one slips in.
- **Tests:** existing ones unedited, the closed-stderr one included.
- **Done:** no behavior change; J1.2A can switch all of them in one place.

### J0.2 — No panic without a home directory
- **Files:** `defaults.rs`, `main.rs`.
- **Do:** `defaults::require_home() -> Result<(), Error>`, over a pure function taking `Option<PathBuf>`; error: `could not determine the home directory: set HOME`. `run()` calls it before anything uses `Paths` and reports it like any command error, exit 1 (`WpArgs::not_started`: status queries 2, `wp run` on one site 255). The `expect`s of `defaults.rs` and `sanitize.rs` can then no longer fail: say so in their comments. Their functions and tests stay as they are.
- **Tests:** the pure function with `None` and `Some`. By hand on Linux: `unshare -U --map-user=54321 env -i PATH=/usr/bin:/bin APVM_CACHE_DIR=… APVM_INVENTORY=… apvm list`.
- **Done:** that command prints one `Error:` line and exits 1; `apvm --version` still works.

### J0.3 — Share the fake server of the tests
- **Files:** `tests/cli_remote.rs`; new `tests/common/lab.rs`.
- **Do:** move `Lab`, its `impl` blocks and their helpers (`fake`, `which`, `id`, `set_mode`, `json`) unchanged, made `pub`. Include it by path, as `common/harness.rs` is.
- **Done:** the same tests pass; the diff only moves code.

### J0.4 — A malformed token is an error, not a panic
- **Why:** a token that cannot be an HTTP header value (a newline, `é`) makes octocrab panic: exit 101 and no document; in napi, `Panic in async function`.
- **Files:** `core/src/github/client.rs`; `core/src/lib.rs` (the `# Panics` notes); the comment in `napi/src/apvm.rs` `create`.
- **Do:** `GitHubClient::new` checks the token as octocrab will use it, before building the client, and returns `Error::Config`. The message never holds the token, or any part of it. Keep the task around napi's `create`.
- **Edge cases:** every source of the token (config file, `GITHUB_TOKEN`, `GH_TOKEN`, `gh`) reaches this check; decide from the code whether a source trims a final newline, and do not change that.
- **Tests:** a newline, a control character, non-ASCII, empty; a normal token still works; the message does not quote it.
- **Done:** no token makes apvm panic.

### J1.1A — Notices: mechanism, `server`/`site`/`group`
- **Files:** `commands/inventory.rs`, `commands/{server,site,group,remote,cache}.rs`; `Console` literals in `cache.rs` and `wp/run/tests.rs` (they need the new field, nothing else).
- **Do:**
  - `Note { kind: &'static str, message: String }` and `notices: Vec<Note>` in `Console`.
  - `console.notice(kind, message)` = `warn` + push. `console.show(text, json)` = `print`, and with `json` the notices are added first by a pure `with_notices(document, &[Note])`: it inserts the key before the final `}`, so the other bytes stay the same; none → unchanged.
  - `print_json_failure` and the JSON views go through `show`. Turn into notices: read-only inventory (`load`, G5), relative path, `mirror-root`, saved untested.
- **Tests:** `with_notices` with 0, 1, 2 notes gives valid JSON, `schema` first; a read-only inventory with `server list --json` and with a refused change; stderr text unchanged.

### J1.1B — Notices: `wp`
- **Files:** `wp/{list,status,run,lifecycle,install}.rs` and their tests.
- **Do:** print documents through `show`; `start_log` → `run_log_unavailable`, `finish_log` → `run_log_incomplete` (G7). In `run_with`, a failure before the report adds `run_log` (path unescaped; the stderr line stays) and the run's own `RunNotes.warnings` as notices (G6). `--ver` ignored joins `RunNotes.warnings` as `version_ignored` (G8): `prepare` has its own console, so a notice there would be lost.
- **Tests:** a log directory that cannot be created, for a read and for a change; `confirmation_required` holds `run_log`; `--quiet` still prints nothing; documents without notices are byte-identical (existing tests).

### J1.1C — Notices: hints
- **Files:** `commands/inventory.rs`, `wp/{list,status,run,lifecycle}.rs` and their tests.
- **Why:** advice printed for people is an output too (D16), but no document holds it: the remedy after an `Error:` line, `diagnose: …` for a site that cannot be reached, `recover: …` after a failed health check.
- **Do:** note each as kind `hint` before the document is shown: remedies in `print_json_failure`, `diagnose` and `recover` where the report is printed. Reuse the functions that make the text, so both say the same. One notice per distinct hint. What reaches stderr today stays as it is.
- **Tests:** a broken inventory, an unreachable site (read, status, change, `wp run`), a failed health check; text output unchanged; a document without advice unchanged.

### J1.2A — Global flag and dispatch, with `list`
- **Files:** `main.rs`, `status.rs`, `commands/{mod,inventory,list}.rs`, new `commands/json.rs`; `pub` on `json()` in `commands/{server,site,group}.rs`; test edits below.
- **Do:**
  - Add `json` to `Cli` ("Print one JSON document on stdout instead of text (progress, questions and errors stay on stderr)").
  - `status::set_best_effort()`, called when `cli.json`: `print_line` then ignores every write error (D11; a full disk too, not only a closed pipe). The other stderr writes already do, except questions (`prompt.rs`): a question that cannot be shown stays an error, exit 1. The "could not start the async runtime" line prints before the arguments are parsed: write it best effort. `println!` still panics on a closed stdout, also inside the build spinner's callback (`Reference:` line): no JSON path may use it. One process-wide flag, so that these calls need no parameter.
  - `Failure::Command` (D4). `Failure::Config` becomes `Redacted { error, message }`: `Display` = the core error, the document says `message` (D12). For the config file: `apvm's config file cannot be read or is not valid: see the error on stderr, or 'apvm config path'`.
  - `json.rs`: `Reply` (D15); `not_yet(command) -> Failure` (temporary, a `Usage`).
  - `main`: the `match` of D15. `list` is done for real, as in §4. `server`, `site` and `group` commands whose `json()` is still false, and all other commands, give `not_yet`: until its phase lands, a command refuses `--json` instead of printing text. Text dispatch stays as it is.
  - Errors before the command (home directory, config file, `connect`, plugin hints: G2) reach the same printing code; fallback `internal_error`.
- **Tests that must change** (they assert that these commands refuse `--json`, which this feature reverses; found by running the suite with the flag added). Remove only the `--json` rows and say why in the commit: `server/tests.rs` `only_reads_and_defaults_take_json`; `site/tests.rs` `only_reads_take_json` and `unlock_parses_and_reaches_the_sites_lock`; `group/tests.rs` `only_reads_take_json`; `tests/cli_inventory.rs` `site_contradicting_and_malformed_arguments` and `group_contradicting_and_malformed_arguments`. The test at `inventory.rs:986` only needs the new variant's name. The other 1148 CLI tests passed (the E2E ones skip themselves without their harness).
- **New tests:** flag before, between and after subcommands, for a command with its own field and one without; `wp run` both sides of `--`; `config set token -- --json` stores the text; a corrupt `config.json` with `list --json` gives one document without the bad value; code of each fallback; storage `InvalidInput`; `not_approved` kept; `Display` equals the core error's.
- **Done:** `apvm --json list` and `apvm --json server list` work.

### J1.2B — Entry point in each module
- **Files:** `main.rs`; `commands/{build,info,cache,config,update,uninstall}.rs`, `commands/skill/mod.rs`.
- **Do:** give each module its final `reply(…, console: &mut Console<'_>) -> Result<Reply, Failure>` returning `not_yet`, and call it from `main`, with the console `execute` has (never a new one).
- **Rule:** the result of an `execute()` that prints its own document is always wrapped, `Ok(Reply::Printed(result))`, never propagated with `?`: that would print a second document.
- **Done:** no phase before J7 except J1.3 needs to edit `main.rs`.

### J1.3 — Argument errors, help, version
- **Files:** new `usage.rs`; `main.rs`.
- **Do:** replace `Cli::parse()` with `try_parse()`. Without `--json`: `error.exit()`, exactly as `parse()` does. With it, pure functions:
  - `json_requested(args)`: an argument equal to `--json` before the first `--`. Compare `OsStr`.
  - `command_at(&clap::Command, args)`: walk down by each argument that names a subcommand of the current one; skip `help`.
  - `document(&clap::Error, args)`, by `kind()`:
    - `DisplayVersion` → version, exit 0. `DisplayHelp` → help, exit 0. Both on stdout only.
    - anything else → error `invalid_input`, exit 2, clap's text on stderr (best effort). `message` = rendered text up to the first blank line, without `error: `. `problems` = one per `ContextKind::InvalidArg` value (`String` or `Strings`), with `location` = that value and `message` = `kind().to_string()`.
    - any argument with a word that starts with `config`, ignoring ASCII case, compared as bytes (D12; this covers `help config X`, `config help X`, `config=X` and a command line quoted as one argument, `"config set token X"`; `configs` only loses detail): `message` = `kind().to_string()`, `problems` = `[]`.
    - `DisplayHelpOnMissingArgumentOrSubcommand` carries no message: use `a command is required`. In practice `--json` alone gives `MissingSubcommand` (verified), which has one.
  - D3: after parsing, `--json` with a quiet command → `Cli::command().error(ErrorKind::ArgumentConflict, …)`, through the same `document`. It replaces the `is_quiet()` arm of `reply` in `main.rs`.
  - A failed runtime start prints a document if `json_requested`.
- **Edge cases:** `--json=true` is an argument error in text (not equal to `--json`); `--json --json` is refused by clap → document; `build --help` holds raw escape codes in its source; clap strips them when printing to a pipe (checked), the document must hold none either.
- **Tests:** each kind above; `--json` + `--quiet` in both orders → one document, exit 2; a secret in each place of `config` that clap refuses (`config X`, `config get|unset|path token X`, `config set token a X`, `config --X`, `config help X`, `help config X`) is not in stdout, ignoring case; existing `usage_errors_exit_with_code_2` unedited.
- **Test that must change:** `tests/cli_remote.rs` `wp_status_refuses_bad_input_before_connecting`, only its row with `--quiet --json`: it asserted an empty stdout, and D3 requires a document there. Exit 2, the stderr check and the other eight rows stay.
- **Done:** G1 closed.

### J1.4 — Documented contract
- **Files:** new `.claude/skills/apvm-cli/references/json.md`; `SKILL.md`; CLI README; root `CLAUDE.md`; `commands/skill/embedded.rs` and `tests/cli_lifecycle.rs` (`SKILL_FILES`).
- **Do:** `json.md` = the rules and limits of §3 in user words, §4 with one section per command group, codes with exit statuses. `SKILL.md`: one bullet for `--json` in "Global conventions" linking to it, a "See also" line; correct the texts saying only some commands take it. README: a short "JSON output" section linking to it. `references/sites.md` stays the home of the existing documents; link, do not copy. `CLAUDE.md`: `--json` as global in the flag list, `references/json.md` in the list of mirrored files, and the rule: *every output of every command has a JSON form; new text goes into the document or a notice in the same change, with a sample in `tests/cli_json/`*.
- **Done:** embedded-files and skill-parity tests pass.

### J1.5 — Coverage test
Done: §5, in `tests/cli_json/`. What later phases need:
- **A new document:** replace the command's `pending(…)` by `runs("<command>", &[sample(<setup>, &[<arguments>])])`, write its file (§5), review it against `references/json.md`. The main sample shows the **full** document, never the empty case (a cache with builds, not `report: null`); that one is a second sample, with a `case` (`Sample { case: "dry-run", ..sample(…) }`).
- **Scenes** (`scene.rs`): `Scene::bare`, `Scene::inventory` (server `qa`, sites `shop` and `blog`, group `all`), `Scene::site(plugins)` (fake server). `<SCRATCH>/bin` is first on `PATH`, for J3's fake tools. `update` and `uninstall` always run from a copy in the throwaway home.
- A sample that cannot run because `Lab` misses a tool fails when `CI` is set, instead of being skipped.
- Run the tests as a normal account that has a name: as root, or as an id without a name, some samples fail.

### J2.1 — `config`
- **Files:** `commands/config.rs`; new `commands/config/json.rs`; `tests/cli_json/config.rs`.
- **Do:** `reply` for the five forms. Extract the pure change logic of `set`/`unset` so both modes share it; text output identical. Put masking in one place: build `Setting` only through a constructor that masks sensitive keys. Unknown key and refused value → `Failure::Redacted` with a fixed message naming the valid keys or values, never what was typed.
- **Edge cases:** unset token → `null`, not `"(not set)"`; an odd token prefix → notice `unknown_token_prefix`; a file other users can read (`warn_if_exposed`) → notice `config_exposed`; `unset` of an unset key → `was_set: false`, exit 0; last key removed → `config_file_removed: true`; as in text, values are the file's, not `APVM_CACHE_DIR`.
- **Tests:** on success, the full token is in neither stream for any of the five, short tokens included. On failure (`config set X token`, `get X`, `unset X`, `set cache X`), it is not in **stdout**, ignoring case, and stderr is today's text. Unknown key → `invalid_input`; corrupt file.

### J2.2 — `cache`
- **Files:** `commands/cache.rs`; new `commands/cache/json.rs`; `tests/cli_json/cache.rs`.
- **Do:** serializable views in the CLI; do not derive `Serialize` in `apvm-storage`. Keep the hints (`with_hint`: they stay in `message`). Notices: `hint` for `` `apvm cache gc` retries failed removals `` when `clean`/`clear` have failures, and for the advice on releases `repair` could not re-index. `verify` with issues: the report as document, outcome `Failure::NotDone` with `cache_damaged` and the current text (`Cache error: verification found N issue(s)`). `clear`: D6, checking that the cache opens before asking.
- **Declined `clear`:** `aborted_document("cache clear")` as the reply's document.
- **Edge cases:** no cache → `report: null` (verify: `ok: true, issues: null`), nothing created on disk; `clean` with failures exits 0 as today; `clear` with a piped `y` and no `-y` → `confirmation_required`, nothing removed.
- **Tests:** each command with a cache, without, and with a corrupt database; exact `problem` for all five kinds.

### J2.3 — `info`
- **Files:** `commands/info.rs`, `tests/cli_json/plugins.rs`.
- **Do:** as §4. Marker needles raw (JSON escapes them).
- **Tests:** every plugin of `list --json` works in `info --json`; unknown plugin → `invalid_input`, exit 1; a builder without variants.

### J3 — `build`
- **Files:** `commands/build.rs`; new `commands/build/json.rs`; `tests/cli_json/build.rs`.
- **Do:** one `say(json, line)` for the header, `Reference:` line and blank line: stdout in text, stderr with `--json` (as `write_shown` in `wp/install/build.rs:306`). Notices: the three ignored-parameter ones, and every `BuildEvent::Warning` through an `Arc<Mutex<Vec<Note>>>` (reporters must be `Send + Sync`), handed to the console when the build ends, **also when it fails**. Clear the `build` ones at the start of each attempt, or an approved retry lists them twice. On failure after the reference was resolved, add a `reference` notice. `commit` and `commit_short` are null for `RefSource::Release`. Convert `BuildFailure`: `NotApproved` → `Failure::NotApproved`, `Core` → `Failure::command` with `build_failed`. The text output of `build` must stay the core error's own (`Failure::Sites` words it differently).
- **With BC:** a timeout arrives as `build_timed_out` through `deploy::error_code` (BC P2.1B); the message naming the flag comes from BC P2.3. The spinner must be cleared before anything is printed.
- **Edge cases:** `--verbose --json`: command output on stderr; warming: `output_dir: null`, artifact paths inside the cache; release downloads; `variant: null` for single-output plugins.
- **Sample (tried: exit 0, offline):** a git repository with `imagify.php` (header `Version: 1.2.3`) and a `bin/build-zip.sh` that writes `generatedpackages/$1`; fake `composer`, `npm`, `curl`, `rsync`, `zip` first on `PATH`; `build imagify HEAD <out> --repo <repo> --trust-fork`.
- **Tests:** document from constructed `BuildOutput`s (all origins, override, fork, local, other repository, warm); `not_approved` without a terminal; a failed build with a warning keeps it; warnings not duplicated by a retry.

### J4.1 — Shared inventory helpers
- **Files:** `commands/inventory/removal.rs`, `commands/inventory.rs` (`pub mod removal`, so callers need no re-export), `commands/remote/render.rs`.
- **Do:** split `remove_confirmed` into `remove_or_decline` (same, but prints nothing when declined) and the current function on top of it. In `render.rs`, extract the per-item builders of `servers_json`/`sites_json` as `pub` so `add` can embed one.
- **Tests:** existing ones unedited; `remove_or_decline` declined prints nothing.

### J4.2 — `server add|edit|remove|defaults`
- **Files:** `commands/server.rs`, `server/render.rs`, `server/tests.rs`, `tests/cli_json/server.rs`.
- **Do:** `json: bool` on `AddArgs`, `EditArgs`, `RemoveArgs`; extend `ServerArgs::json()`, which turns the command on in `main`. `add`: with `--json` do not print the test report as text, except on stderr right before the question. A failed test that is not saved prints `{ok: false, added: false, …}` and returns `TestFailed` (already "reported"). Saved anyway: `ok: true, added: true`. G3: add `changed` to `defaults` after a change only, and remove its line from `MISSING_FIELDS` (`tests/cli_json/proof.rs`).
- **One document per run:**
  - A test that fails and is not saved is `Failure::TestFailed`, already reported: only then print `added: false`. `save_anyway` can also return `Failure::Prompt`, and the save can be refused: those are `Err`s that get an error document from the caller. A document on every `Err` prints two.
  - After the test and before `save_anyway`, pass each of `servers_hints(std::slice::from_ref(&result))` to `console.note_once(HINT, …)`: a refused `add` loses them otherwise.
  - Removals: `inventory::removal::remove_or_decline`, never `remove_confirmed` (it prints text on stdout). Declined: `ABORTED` to `console.err`, then `aborted_document("server remove")`.
- **First:** rename `remote::render`'s `ServerJson`/`SiteJson` to `ServerTestJson`/`SiteTestJson` (`server/render.rs` has a `ServerJson`, the record, and `add` needs both), and say in `aborted_document`'s doc that of the `wp` commands only `run` uses it (the others add `dry_run`).
- **Edge cases:** unchanged edit → `changed: []`; declined removal → `aborted` on stdout, `Aborted. Nothing changed.` on stderr; `--no-test` → `test: null`; the record is read back after saving, so `sites` is right.
- **Tests:** through `Fixture`/`Recorder`: each outcome gives one document in `out`; `defaults --json` without a change stays exactly as today.

### J4.3 — `site add|edit|remove`
- **Files:** `commands/site.rs`, `site/render.rs`, `site/tests.rs`, `tests/cli_json/site.rs`.
- **Do:** as J4.2, plus `joined`; include `groups` in `changed` when a group was joined, as the text does.
- **One document per run:** `add` calls `remote::save_tested` as `server add` does, with a `SiteResult::report` (`sites_text`, `sites_hints`): it asks, saves and tells each notice. `save_anyway` is then private.
- **Order:** `add` and `edit` print their result before `warn_deprecated`: keep that `2>&1` order in text, but with `--json` tell the notice before the document.
- **`groups`** of the record come from the saved inventory (`update_tracked`), in its order, never from `joined`, which is in the order named.

### J4.4 — `site unlock`
- **Files:** `site/unlock.rs`, `site/unlock/tests.rs`, `commands/site.rs` (`json()`), `tests/cli_json/site.rs`.
- **Do:** with `--json`, the holder goes to stderr before the question, and into a `lock_holder` notice when the command ends without a `holder` field (`confirmation_required`, `aborted`, a failed removal) or with another holder in it (`changed`, and `not_ours` when the lock was replaced since it was shown). `changed` and `not_ours` print `ok: false` and return the existing `NotDone` (`site_locked`, exit 1).
- **One document per run:** only `changed` and `not_ours` (`NotDone`) are already reported. A failed SSH or lock command, or no terminal, gets the caller's error document, which needs the `lock_holder` notice. The lock may be gone then: the connection can drop right after the removal.
- **Tests:** all five outcomes, declined, no terminal.

### J4.5 — `group add|edit|remove`
- **Files:** `commands/group.rs`, `group/render.rs`, `group/tests.rs`, `tests/cli_json/group.rs`.
- **Do:** as J4.2 without connections. `changed` uses the names the text shows (`sites` first). `remove` lists the sites the group had, as the text does.
- **One document per run:** as J4.2's removals.

### J4.6 — A question nobody can see is refused
- **Why:** with `--json` the question and what it is about go to stderr, but only stdin is checked (`prompt::confirm_on_terminal`). With `2>/dev/null` on a terminal apvm waits silently and a typed `y` removes a lock, a cache or a site (found by the audit of J4.4).
- **Files:** `crates/cli/src/commands/inventory.rs`, `prompt.rs`, `main.rs` if the console needs to know, their tests, `tests/cli_remote.rs`, `references/json.md`.
- **Do:** with `--json`, ask only when stdin **and** stderr are terminals (as D7 for builds), else `confirmation_required`, nothing done. One place for every command that asks. The refusal's message says which one is missing. Text mode does not change.
- **Tests:** each command that asks, on a pseudo-terminal with stderr sent to a file; text mode in the same setup asks as today.
- **Depends on:** J4.4. **Effort:** s. **Difficulty:** low.

### J4.7 — Unlock a site whose lock file is damaged
- **Why:** a holder file with a malformed token (cut short by a full disk) can never be unlocked: `LockToken::parse` drops the token, the removal sends an empty one, the script reads the real text, and every run ends as `changed` ("run the command again to see it"). Older than `--json`; fails closed.
- **Files:** `crates/sites` (lock parsing and the removal script), its tests.
- **Do:** compare what was shown with what is there now also for a holder without a valid token, and remove it only if it is the same and the identity's own directory. Never remove a lock that changed since it was shown. No remote text unescaped or unquoted in the script.
- **Tests:** token missing, malformed, empty file, no file; the same lock replaced by a valid one or by another damaged one during the question.
- **Depends on:** J4.4. **Effort:** s. **Difficulty:** medium.

### J5.1 — `skill`
- **Files:** `commands/skill/mod.rs`; new `commands/skill/json.rs`; `tests/cli_json/skill.rs`.
- **Do:** make `install`/`uninstall` return their `TargetResults` to a thin caller; stderr identical in both modes. Notices: `outside_git`; `hint` for "Agents reading these directories…". Any failed target: `ok: false`, all targets listed, `NotDone` with `skill_failed` and today's text.
- **Edge cases:** `files` always present (text lists them only with `--verbose`); no home directory → error document.
- **Tests:** both scopes, one target, one refused of two, uninstall when absent; the frozen `d9_*` tests unedited.

### J5.2 — `update`
- **Files:** `commands/update.rs`; new `commands/update/json.rs`; `tests/cli_json/update.rs`.
- **Do:** split `execute` into a `run` that fills an `UpdateReport` as it goes, so a failure after the versions are known keeps them (D17); both modes call it, stderr identical. `refresh_global_skill` returns its plan and outcome besides printing. Notices: `hint` for the missing-target hint, "Restart your shell…" and, after a failed refresh, the command to run.
- **Edge cases:** already latest → `ok: true, updated: false`, `artifact`/`bytes`/`sha256`/`skill` null; checksum mismatch → `ok: false`, both hashes, `error.code: update_failed`, binary untouched; refresh failure → `updated: true`, `skill.error` set, exit 0.
- **Tests:** documents from constructed reports, one per edge case and one failed download; these are what `Exempt` names. Switch the row of `update` to `Exempt` in the change that makes it answer: no test may run it, as octocrab would call api.github.com (the suite reads `not_yet("update")` in `commands/update.rs` instead, and fails once it is gone). Manual check with an installed copy in a throwaway `HOME`: the already-latest path before release.

### J5.3 — `uninstall`
- **Files:** `commands/uninstall.rs`; new `commands/uninstall/json.rs`; `tests/cli_json/uninstall.rs`.
- **Do:** the same split. With `--json`, ask with `confirm_on_terminal` (D6), after showing the plan on stderr. If the binary cannot be removed, the document lists the skills already removed, with `ok: false` and `error` (D17). Notice: `hint` for the PATH entries left behind.
- **Declined:** `aborted_document("uninstall")` as the reply's document.
- **Edge cases:** a non-empty `bin/` → `bin_dir_removed: false`; on Windows it can be true, as self-replace 1.5.1 moves the exe out of `bin/` at once and only deletes it after the exit; both targets sharing one directory → one entry with two `targets`; a refused skill does not stop the uninstall (`ok: true`).
- **Tests:** only on `installed_copy()`; piped `y` without `-y` → `confirmation_required`, binary still there; a read-only `bin/` with an installed skill → the skill is `removed`, `ok: false` (skip as root).

### J6 — `wp install` packages and build
- **Files:** `wp/install.rs`, `wp/install/build.rs`, `wp/lifecycle.rs`, `wp/lifecycle/json.rs`, `wp/install/tests.rs`, `tests/cli_json/wp.rs`.
- **Do:** carry the inspected zips in `RunNotes` and print `packages` in plan and result, for `install` only (`skip_serializing_if` elsewhere, so other lifecycle documents do not change). For a build, list the declared plugin and variant with `source: "build"`; `version` and `file` are null when not built (dry run, or nothing to do). `build`: `BuildEngine::bind` has the finished `BuiltPackages` (`output()`, `packages()`), but `apply` drops them, so copy what the document needs in `bind` and hand it over through a new `Engine` method with an empty default, like `take_log_notes`. Reuse J3's body. Collect the build's warnings as J3 does. Remove the three `wp install` lines from `MISSING_FIELDS` (`tests/cli_json/proof.rs`), and add a sample with a `build`.
- **Tests:** zip, build, both, dry run; `source` for each `cache` value, `--repo`, `--from-repo`, and null for `--zip`; a finished build then declined, and refused without a terminal; a zip name with an ESC is raw in `file`; a build with J3's fixture on `Lab`; a failed build keeps its notices; exact documents of `activate` unchanged.
- **`source`:** in plan and result, from the `BuildPackageRequest` that `source_text` shows; one function decides `cache` for both.
- **Package warnings:** `file` raw in JSON; `file_text` (escaped) only in text and stderr. A notice's message, which starts with the file, stays escaped.
- **Also:** a build that failed holds the `reference` notice of J3. A build that finished before the run was declined, refused or failed (second question, `bind`) is in the `aborted` or `error` document as the same `build`: `BuildEngine::bind` must keep it before `P::bind`, which can fail.

### J7 — Close the gate, final docs
- **Files:** `main.rs`, `commands/json.rs`, `tests/cli_json/*`, `references/json.md`, README, `SKILL.md`, `CLAUDE.md`, this plan.
- **Do:** delete `not_yet`, the `json()` guards in `main`, `Pending` and `MISSING_FIELDS` (empty by then). Compare each document of `references/json.md` with real output, and each command's text with D16. Trim this plan to decisions and limits.
- **Notes for BC P3:** `--json` everywhere; argument errors of commands that already had `--json` now print a document too (stdout was empty); new codes; `notices`; new fields in `server defaults` and `wp install`; `cache clear --json` and `uninstall --json` need `-y` without a terminal; the token stays masked; no home directory is now an error, exit 1 (status queries 2, one-site `wp run` 255).
- **Done:** walk test green, `update` its only exemption; BC P3 may start.

## 7. Risks

| Risk | Mitigation |
|---|---|
| Text output changes by accident | D14; existing text tests unedited, except the six named in J1.2A |
| Two documents, or none, on some failure | D15; the walk test checks for exactly one |
| A command accepts the global flag but prints text | It refuses `--json` until its phase lands (J1.2A); success samples; J7 blocks the release |
| Token leak into logs | One masking constructor, D12, tests that search stdout ignoring case |
| The contract is hard to change later | Schema 1 only gains fields; documented once, in `json.md` |
| Adding `notices` to a finished document breaks it | One pure function, tested by parsing; unused when there are none |
| Conflicts between parallel phases, or with BC | Waves of §6: no file in two lanes; one test file per group; docs owned by J1.4, J7 and the supervisor |
| Tests delete a real binary or touch the real home | `Sandbox`, `installed_copy()` |
| Output lost to a full disk with exit 0 (observed with `/dev/full`; existing behavior of `--json`) | Documented: an empty or cut stdout is not valid JSON. Not changed in 3.6.0 |

## 8. Decided

Defaults chosen by the supervisor and told to the user; still open to objection.

| # | Question | Decision |
|---|---|---|
| Q1 | `build --json`: one document, or live progress too? | One final document (D8) |
| Q2 | `cache clear --json` and `uninstall --json` without `-y` and without a terminal? | Refused, `confirmation_required` (D6) |
| Q3 | JSON for the "update available" notice? | No `update --check` in 3.6.0; the notice is the one deliberate exception (D10) |

## 9. Not verified

- `update --json` end to end on macOS. Checked by hand on Linux arm64: already latest, updated (a copy built as 0.0.1), binary not replaceable.
- Windows behavior of `uninstall --json` and `update --json` (read from the code, self-replace 1.5.1 included, never run). An error after the exe has left `bin/` (its helper process does not start) is reported as "not removed", in text mode too; older than `--json`.
- J3's build fixture inside `wp install` (J6).
