# Time limits for the build of an install

Status: **planned** for **3.8.0**. Settles Q1 of [3.7.0-build-dedup](3.7.0-build-dedup.md#7-open-questions-for-you) and half of a row of [build-cancel-and-hardening §3](build-cancel-and-hardening.md#3-not-in-360) ("BC"; its rules, §2, stay in force). Paths are under `crates/` unless they start with `.claude/`, `docs/` or `__tests__/`. Checked against 3.7.0 (`0217254`).

## TL;DR

- **New:** `apvm wp install <PLUGIN> <GIT_REF> --build-timeout <SECS>` and `--build-step-timeout <SECS>`; napi `installBuild()` gets `buildTimeoutMs` and `buildStepTimeoutMs`.
- **Same meaning, range and defaults** as `apvm build --timeout`/`--step-timeout`: 1 h and 30 min, 1 to 86400 s (napi: 1 to 86400000 ms), no "off". Waiting for an identical build counts, and takes a quarter at most.
- **They limit the build only**, never the work on the sites. With `--zip` alone they are refused, as every build option is.
- **A stopped install now names the option to raise**, instead of the detour over the cache.
- **Small:** the core has all the machinery; one field is missing (`BuildPackageRequest::limits`). Three phases (core, then CLI and napi in parallel), then the release.

## 1. What exists

| Fact | Where |
|---|---|
| `BuildLimits { build, step }`: defaults, zero check, longest wait. `Apvm::build` applies it | `core/src/commands/deadline.rs`, `core/src/lib.rs` |
| An install's build is a `BuildPackageRequest`, turned into a `BuildRequest` by the private `build_request`, which sets no limits: hence the defaults | `core/src/deploy.rs` |
| `BuildPackageRequest` and `InstallBuildRequest` are `#[non_exhaustive]`, made with `new` and setters | same |
| Opening the `--repo` clone: `LocalRepo::open_within(dir, limits)`, called with `BuildLimits::default()` by `InstallArgs::local_source` | `cli/src/commands/wp/install.rs` |
| Range and message of the options: `limit_parser`, `MAX_LIMIT_SECS` | `cli/src/commands/build.rs` |
| Which option raises a reached limit: `limit_option` (`None` at 24 h). Used by the text error and `--json` hint of `apvm build`, and by `failure_advice` of installs | `cli/src/commands/build/approval.rs`, `build/json.rs`, `wp/lifecycle/text.rs` |
| napi's equivalents: `build_limits`, `limit` / `limit_option`, `retry_hint` | `napi/src/types.rs`, `error.rs`, `apvm.rs`, `sites_install_build.rs` |

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | Names and meaning: see TL;DR (names decided by the user). | `--timeout` already means something else in the `wp` commands. |
| D2 | **Accepted with every build source**: registry reference, `release:` (step `download the release`), `--repo`, `--from-repo`, `--no-cache`; also beside `--zip` (they then limit the build only). **Refused with `--zip` alone**, by clap, exit 2 (`<PLUGIN>` missing). | Same rule as `--no-cache`, `--trust-fork`, …: an option that does nothing is refused, not ignored. |
| D3 | clap: `requires = "plugin"` together with `default_value_t`. | Tried with clap 4.6.10 (the locked version) on a copy of this argument layout: a default does not trigger `requires`; a typed value does, even one equal to the default. So `--zip` alone goes on working. |
| D4 | **`--dry-run` accepts them and builds nothing.** The CLI opens the `--repo` clone also then, within the given limits. napi's `dryRun` opens nothing; the values are still checked. | As today. |
| D5 | **`--repo`:** both limits also bound opening the clone before the plan, on a clock of its own. | As `apvm build`; `open_within` takes the same `BuildLimits`. |
| D6 | **After a yes to `[y/N]`** the build starts with full limits again. The time your answers take, the plan and the apply never count. | Each attempt clones the same request (`ApvmPackager::attempt`); same as `apvm build`. |
| D7 | **Zero:** CLI and napi refuse it when reading the arguments. Rust callers get `Error::Config` (`invalid_input`) from `Apvm::install_build` **before any site is contacted** (new check). `None` stays "no limit", for Rust callers only. | `Apvm::build` checks too, but only after every site was planned. |
| D8 | **Maximum:** 86400 s; `limit_option` then gives `None`, so no advice that cannot be followed. A step limit above the build limit is allowed. | BC D8. |
| D9 | **A stopped build gives one line:** `advice: raise the limit with --build-step-timeout <SECS>` (or `--build-timeout`), on stderr and as a `hint` notice with `--json`. It replaces the two "put it in the cache first" / "install the zip" lines. The error itself stays as it is, without an option in it. | Same words as `apvm build --json`. The detours were there only for want of an option. |
| D10 | **A `--repo` clone not opened in time** keeps its line (`advice: the --repo directory did not answer in time; check its disk or network mount`), followed by the line of D9. | The limit can now be a short one the user typed, so the disk is no longer the only possible cause. The disk stays first: at the default 30 min it is the likely one. |
| D11 | **Run log:** the `build:` line ends ` build-timeout <T>` and/or ` build-step-timeout <T>`, each only if it differs from its default, after ` repo '…'`. `<T>` as in the error (`2 h`, `90 min`, `1500 ms`; `none` for a Rust caller's `None`). | The line records every input of the build; nothing changes for a run without the options. |
| D12 | **No new `--json` field, no new text in the plan** (`Source …` line). | `apvm build` does not show its limits either. The error names the one reached. |
| D13 | napi: refused values **reject** with `InvalidArg` (`build()` throws synchronously on a wrong type): `apvm.installBuild(): ` + the shared range message, or `` `options.buildTimeoutMs` must be a number, got a string ``. `null` and `undefined` are the default. `err.timeoutMs` and `err.step` keep their names: they describe the error, not the option. | `installBuild()` reads its options itself (`Fields`) and rejects for all of them. |
| D14 | No existing helper changes its behavior; the CLI's `limit_option` gets a parameter, napi's shared helpers get a sibling that takes the option names. | Shared parsing without duplicates; napi's own tests of those helpers stay untouched. |

**Not in scope:** cancelling an install (`signal` on `installBuild()`). Possible for the part before the apply (dropping `Build::make`'s future stops the build), but it needs a rule for a site that is already changing (BC §3).

**Compatibility:** no option given = same behavior, except the advice of D9 and D10. Rust: a new public field on a `#[non_exhaustive]` struct breaks nobody.

## 3. Phases

| Phase | Depends on | Parallel with | Effort | Difficulty |
|---|---|---|---|---|
| P1 core | – | – | XS | low |
| P2A CLI | P1 | P2B | S | low to medium |
| P2B napi | P1 | P2A | S | low to medium |
| P3 release | P1–P2B, and P1–P6 of the [license plan](wp-rocket-license.md) if it ships in 3.8.0 too | – | XS | low |

Stack: as it is (Rust edition 2024, clap 4.6, napi 3, vitest 5). **No new dependency.** Every phase ends with the validation of `AGENTS.md`, with `RUSTDOCFLAGS="-D warnings"` for `cargo doc`, as CI does; run apvm and the tests with `APVM_CACHE_DIR` and `APVM_INVENTORY` set to throwaway paths.

### P1 — Core: an install's build has limits

**Goal:** `BuildPackageRequest::limits` reaches the build.

`core/src/deploy.rs`:

1. Import `BuildLimits` and `crate::error::limit_text`.
2. `BuildPackageRequest`: `pub limits: BuildLimits` after `from_repo`; `new` sets `BuildLimits::default()`; setter `#[must_use] pub fn limits(mut self, limits: BuildLimits) -> Self`, documented like `BuildRequest::limits`: covers the build only, not the plan or the apply; zero is refused.
3. `build_request`: add `.limits(request.limits)`; adapt its doc.
4. `Apvm::install_build`: `request.build.limits.check()?;` as its first line; name `Error::Config` in `# Errors`.
5. `log_line`: append `limits_log(&self.limits)` after `{repo}` (D11); adapt its doc.

```rust
fn limits_log(limits: &BuildLimits) -> String {
    let default = BuildLimits::default();
    [
        ("build-timeout", limits.build, default.build),
        ("build-step-timeout", limits.step, default.step),
    ]
    .into_iter()
    .filter(|(_, limit, default)| limit != default)
    .map(|(name, limit, _)| format!(" {name} {}", limit.map_or("none".into(), limit_text)))
    .collect()
}
```

`core/src/commands/deadline.rs`: the doc of `BuildLimits` also names `BuildPackageRequest::limits`.

`core/README.md`: "Time limits and cancelling" (`limits` also on `BuildPackageRequest`; the sentence "always has the default ones" goes); the setter list and the `log_line()` description in the deploy section.

**Tests** (`core/src/deploy/tests.rs`; no existing test changes):

- Limits given (`2 h`, `90 min`) are in the `BuildRequest`, also after `.fork_approval(Any)`. `an_installs_build_has_the_default_limits_also_once_approved` stays.
- `log_line`: unchanged with the defaults, and with defaults set explicitly; one limit; both, in order, after ` repo '…'`; `None` → `none`; `1500 ms`.
- `install_build` with a zero limit (`build`, then `step`): `Error::Config`, `error_code` = `invalid_input`. The target is an unknown site, whose own refusal (`Error::Sites`) would show that the check came too late.

**Done when:** the validation passes, and `apvm wp install` behaves exactly as before.

### P2A — CLI: the two options

**Goal:** both options work, and every text about an install's limits is right.

**Code:**

1. `cli/src/commands/build.rs`
   - `limit_parser` becomes `pub(crate)`; its doc and that of `MAX_LIMIT_SECS` name all four options.
   - New `pub(crate) fn build_limits(build_secs: u64, step_secs: u64) -> BuildLimits`; `BuildArgs::limits` calls it.
   - Correct the comment "an install's build always has the default limits" (on `timeout`): an install has options of its own, because `--timeout` means something else in the `wp` commands.
2. `cli/src/commands/build/approval.rs`
   - `pub struct LimitOptions { build: &'static str, step: &'static str }` with the constants `BUILD_LIMITS` (`--timeout`, `--step-timeout`) and `INSTALL_LIMITS` (`--build-timeout`, `--build-step-timeout`).
   - `limit_option(error, options: &LimitOptions)`. `BuildFailure`'s `Display` passes `BUILD_LIMITS`; its doc no longer says that installs have no option.
   - New `pub fn raise_advice(error: &Error, options: &LimitOptions) -> Option<String>`: `advice: raise the limit with {option} <SECS>`.
3. `cli/src/commands/build/json.rs`, `failed`: use `raise_advice(&error, &BUILD_LIMITS)`. The output does not change.
4. `cli/src/commands/wp/install.rs`
   - `InstallArgs`: two fields after `origin` (backticks around `<PLUGIN>`: rustdoc reads it as an HTML tag otherwise):

     ```rust
     /// With `<PLUGIN>`: stop the build when it takes longer than this in
     /// all, in seconds (at most 86400: 24 h)
     ///
     /// Limits the build only, not the work on the sites; starts anew once you
     /// approve untrusted code. Waiting for another build of the same artifacts
     /// counts: at most a quarter of this time, or --build-step-timeout if
     /// shorter (15 min by default). Opening the --repo clone comes before the
     /// build and is stopped when it alone takes this long.
     #[arg(long, value_name = "SECS", requires = "plugin", value_parser = limit_parser,
           default_value_t = BuildLimits::DEFAULT_BUILD.as_secs())]
     build_timeout: u64,
     /// With `<PLUGIN>`: stop the build when one of its steps takes longer
     /// than this, in seconds (at most 86400: 24 h)
     ///
     /// The steps of `apvm build --step-timeout`, opening the --repo clone
     /// included. --build-timeout still ends the whole build: raise both for a
     /// step that needs longer than that.
     #[arg(long, value_name = "SECS", requires = "plugin", value_parser = limit_parser,
           default_value_t = BuildLimits::DEFAULT_STEP.as_secs())]
     build_step_timeout: u64,
     ```

   - `fn limits(&self) -> BuildLimits` (`build_limits(…)`).
   - `local_source`: `self.limits()` instead of `BuildLimits::default()`; adapt its `# Errors`.
   - `packager`: `packager.local(local).limits(self.limits())`.
   - Module doc: add both to `SOURCES`.
5. `cli/src/commands/wp/install/build.rs`: `ApvmPackager::limits(mut self, limits: BuildLimits) -> Self`, beside and like `local`. The log line and every attempt read this one request.
6. `cli/src/commands/wp/lifecycle/text.rs`
   - `failure_advice`: for `Failure::Core(error)` the `raise_advice(error, &INSTALL_LIMITS)` as one `HINT`, else empty.
   - `unopened_advice`: its line, then the one of `raise_advice` (D10).
   - Adapt both docs.
7. `cli/src/commands/wp/mod.rs`, second paragraph of `Install`'s help:

   > A build made here is stopped after 1 h in all (--build-timeout), or 30 min in one step (--build-step-timeout), and so is opening the `--repo` clone before it. Waiting for an identical build counts: at most a quarter of --build-timeout, or --build-step-timeout if shorter (15 min by default).

**Existing tests that must change**, as they pin what D9 and D10 replace (say so in the commit message):

| Test | Change |
|---|---|
| `wp/install/build/tests.rs`: `a_build_stopped_at_a_limit_changes_nothing_and_says_how_to_give_it_longer` | exactly one advice line, with the install's option; the hints equal it. The rest stays (error text, nothing applied, log) |
| `wp/install/build/tests/document.rs`: `a_build_that_failed_keeps_what_it_told` | `TimesOut` gives 1 hint instead of 2 |
| `wp/lifecycle/tests.rs`: `a_clone_not_opened_in_time_is_told_with_what_to_check` | two lines and two hints, in this order |
| `cli/tests/cli_commands.rs`: `installs_help_says_what_limits_its_build_and_how_to_get_around_it` | the new help text; rename to `installs_help_says_what_limits_its_build_and_how_to_change_it` |

`clap_refuses_a_partial_build_source_and_build_options_without_one` keeps its check that `--timeout` and `--step-timeout` are unknown to `wp install`.

**New tests:**

- `wp/install/tests.rs`
  - Limits: none given, one, both, a step limit above the build limit, the bounds 1 and 86400.
  - Refused for both options (`0`, `86401`, 40 digits, `1.5`, `30m`, `-1`, empty), typed as `--option=value` like in `a_time_limit_is_a_whole_number_of_seconds_up_to_a_day` (`--build-timeout -1` is an `UnknownArgument`): `ValueValidation`, naming the option and `seconds from 1 to 86400 (24 h)`.
  - With `--zip` alone each is `MissingRequiredArgument` naming `<PLUGIN>`, also with its default value (`3600`, `1800`). With a build beside `--zip` it parses, and `--zip` alone without them too (D3).
- `wp/install/tests/local.rs`
  - Like `a_clone_not_opened_in_time_ends_the_install_before_anything_is_reached`, with `--build-step-timeout 60` and with `--build-timeout 60`, once with `--dry-run`: advancing the clock by 60 s ends it (`… did not finish within 1 min`), nothing reached. The existing test stays: it covers the default.
  - `prepared` puts the limits in the packager's request, and the log note ends with them.
- `wp/install/build/tests.rs`: a build stopped at 24 h gives no advice (add a limit to the fake's `TimesOut`, or call `failure_advice` directly).
- `build/approval.rs`: `limit_option` and `raise_advice` for both option sets, step and build, the maximum, another error.
- `cli/tests/cli_json/wp.rs`, with the real binary: a scene like `with_broken_build` whose script is `sleep 30\n`. Run `install(&scene, &[FROM_GITHUB, &["--build-step-timeout", "3"]].concat(), 1)` and check:
  - `error.code` is `build_timed_out`; the only `hint` is `advice: raise the limit with --build-step-timeout <SECS>`;
  - `wp_changes()` is empty;
  - the run log's `build:` line ends ` build-step-timeout 3 s`, and its last line has `failed: build_timed_out: `;
  - do not check which step it was: on a slow machine an earlier one is stopped.

**Docs, same commit:**

| File | What |
|---|---|
| `cli/README.md` | Build Command: "It does not share `--timeout` …" → names the install's own two. "Time limits": the paragraph and list "The build of `apvm wp install` … have the default limits and no option", and the one on `advice:` lines, become: the options, that they limit the build and opening the clone, never the sites, need `<PLUGIN>`, and D9/D10. "Identical builds": for an install `--build-timeout` / `--build-step-timeout`. The `install` row of the `wp` command table. `wp install` section: "which an install cannot change" → the options; the ` build-timeout …` suffixes of the `build:` line |
| `.claude/skills/apvm-cli/SKILL.md` | option table of `build` ("Not an option of `apvm wp install`" → `--build-timeout` there), "Time limits", "Identical builds" (as in the README), the synopsis of `install` in the `wp` table, the `wp install` paragraph ("cannot change"; "opened within 30 min"), the row of the error table, an example with the options |
| `.claude/skills/apvm-cli/references/sites.md` | `SOURCES` synopsis of `wp install`; the `build_timed_out` passage (the way over the cache and `commit:<sha>` goes); format of the `build:` line; "not opened within 30 min" and its advice; the row in the table of codes |
| `AGENTS.md` | the two options in the list of `install`'s SOURCES; the suffixes in the list of run log texts |

`references/json.md` needs no change: `build_timed_out` and `hint` are described in general.

**Done when:** the validation passes; every row of the docs table is done; no text says any more that an install cannot change its limits (`grep -rnE "cannot (raise|change)|no (such )?option|[Nn]ot an option|not share|default limits|only ones an install|(opened|not opened) within 30" crates/cli .claude/skills` shows only other subjects); and the output of `apvm build` is unchanged (its tests pass unmodified).

### P2B — napi: `buildTimeoutMs`, `buildStepTimeoutMs`

**Goal:** the same for `installBuild()`.

**Code:**

1. `napi/src/types.rs`
   - `pub(crate) struct LimitNames { pub build: &'static str, pub step: &'static str }` with the constants `BUILD_LIMITS` (`timeoutMs`, `stepTimeoutMs`) and `INSTALL_LIMITS` (`buildTimeoutMs`, `buildStepTimeoutMs`).
   - `pub(crate) fn named_limits(names: &LimitNames, build, step)` has the body of `build_limits`; `build_limits(…)` calls it with `BUILD_LIMITS`.
2. `napi/src/error.rs`
   - `pub(crate) fn named_limit_option(err, names: &LimitNames)` has the body of `limit_option`, which calls it with `BUILD_LIMITS`.
   - New `pub(crate) fn longer_hint(option: &str, calls: &str) -> String`: ``. To give it longer, raise the option `{option}` (milliseconds) of {calls}``.
3. `napi/src/apvm.rs`: `retry_hint` uses `longer_hint` (calls: `` `build()` or `warmCache()` ``; same message as now). Doc of `installBuild()`: the list of options and the `BuildTimedOut` part.
4. `napi/src/sites_install_build.rs`
   - `BUILD_KEYS`: both keys at the end.
   - `JsInstallBuildOptions`: `build_timeout_ms` and `build_step_timeout_ms`, `Option<Either<f64, Null>>`, after `from_repo`, documented like `BuildOptions`' (range, default, what counts), plus: the build only, not the sites.
   - A pure `fn install_limits(build: Option<f64>, step: Option<f64>) -> Result<BuildLimits, String>`: `named_limits(&INSTALL_LIMITS, build.map(Either::A), step.map(Either::A)).map_err(named)`.
   - `read_install_build`: read both with `fields.number(…)?` (accepts `null`, checks the type), then `.limits(install_limits(…)?)` on the request `origin.apply` returned. Never use `fields.integer`: it allows 0 and words the range differently.
   - `retry_hint`: `named_limit_option(error, &INSTALL_LIMITS).map(|option| longer_hint(option, "`installBuild()`"))` instead of the text about the cache; adapt its doc, the module doc and that of `read_install_build`.

**Existing tests that must change** (say why in the commit message):

| Test | Change |
|---|---|
| `sites_install_build/tests.rs`: `a_build_stopped_at_a_limit_says_how_to_install_one_that_needs_longer` | ends with the hint of `longer_hint`, naming the install's option; rename to `…_says_how_to_give_it_longer`. The code and log line checks stay |
| `__tests__/sites-install-build.test.ts`: refusal `zips (install()’s)` | its message lists every allowed key: add the two at the end |

**New tests:**

- `sites_install_build/tests.rs`
  - `install_limits`: absent → defaults; one given; both; 1 and 86400000; a step limit above the build limit.
  - Refused, naming call and option: `0`, `-1`, `1.5`, `NaN`, `Infinity`, `86400001`, `4294967297`.
  - No hint at 24 h. Both are keys of this call and not of `install()`.
- `napi/src/error.rs`: `named_limit_option` with the install's names.
- `__tests__/sites-install-build.test.ts`
  - Rows in the refusal table: `buildTimeoutMs: 0`, `buildStepTimeoutMs: 1.5`, a string (`must be a number, got a string`); `null` for both beside `pro-de,pro-en` reaches `VariantConflict`, so it is accepted.
  - `dryRun` with both: resolves, the log's `build:` line ends with them, nothing is built.
  - A stopped build, offline: a `repoPath` repository made as in the `repoPath` test, `trustFork: true`, `buildTimeoutMs: 1`. It rejects with `BuildTimedOut`, `timeoutMs: 1`, `step: null`, the hint; `err.log` ends `failed: build_timed_out: <message>`; no site changed. The same with `buildStepTimeoutMs: 1`: `step` is a string (do not check which).
  - `// @ts-expect-error` for a string as `buildTimeoutMs`; the call rejects.

**Docs:** `napi/README.md`: "Time limits" (both options; the paragraph "`installBuild()` always has the defaults" becomes: its own two options, the build only, no site changed when it rejects; a wrong type throws synchronously for `build()` and `warmCache()`, but rejects for `installBuild()`), "Identical builds" (`buildTimeoutMs` / `buildStepTimeoutMs` for `installBuild()`), the `installBuild` entry (options; the `build:` line), the `BuildTimedOut` row, the `InvalidArg` row (a limit out of range).

`index.js`, `index.d.ts` and `*.node` are made by CI: build them to run the tests, restore them before the commit.

**Done when:** the validation passes, `npm run typecheck` and `npm test` too; `grep -rnE "cannot give it longer|no option|always has the defaults" crates/napi/src crates/napi/README.md` shows only other subjects; and `build()`'s and `warmCache()`'s messages are unchanged (their tests pass unmodified).

### P3 — Release 3.8.0

The one release phase for this plan and the license plan (its P7).

1. Version, as in `7fb3863`: `Cargo.toml`, `Cargo.lock`, `package.json`, `package-lock.json`, the two version lines of `SKILL.md` (a test checks it).
2. **Gate before the tag: the `apvm-cli` skill matches exactly the version being released.** With the release build, walk the `--help` of `apvm` and of every subcommand, at every level. Compare commands and options with `SKILL.md` and `references/` in both directions: nothing missing, nothing that no longer exists. Then check that every behavior, default and text changed since the last tag (`git log`, `git diff`) is described. Fix the skill first; any later code change repeats the gate.
3. Plans: mark this one released and trim it to what outlives the release. BC §3: the row "Cancel and custom limits …" keeps only the cancel. 3.7.0 plan: remove the row "Custom limits for installs" (§4) and Q1 (§7).
4. Release notes: the options; the changed advice lines and `hint`s (scripts that match them); the suffixes of the `build:` log line.
5. CI green and gate 2 passed, then the tag and the release as for 3.7.0 (assets against `checksums.txt`, `apvm update` from 3.7.0).

## 4. Shared with the WP Rocket license plan

[wp-rocket-license.md](wp-rocket-license.md) also adds an option to `wp install` and `installBuild()`; its §5 lists the shared files.

- **Parallel with this plan:** its P1, P2A, P2B and P4A. Of our code files, only its P1 touches any, with one line each: `error_code` in `core/src/deploy.rs`, `core_error_status` in `napi/src/error.rs`. Its P3 meets P2A only in `build/json.rs`.
- **Order:** P1–P2B here merge before its P4B and P5A, which add to the same places. Keep both additions, this plan's first: in the `build:` log line the limits come before ` license …`.

## 5. Risks

| Risk | Mitigation |
|---|---|
| A limit typed too short stops a healthy build | It is stopped before any site is locked; the error and the advice name the limit and its option |
| Someone takes `--build-timeout` for a limit of the whole install | The help, the READMEs and the skill say "the build only" |
| Scripts match the old advice lines or `hint`s | Codes stay; release note |
| Text is missed somewhere and still says an install cannot change its limits | The `grep` in P2A's definition of done |
| Tests with real limits are unstable on a loaded machine | No test checks which step was stopped; the paused clock where no real process is needed |
| Merge conflicts with the other plan | §4 |

## 6. Not verified

- The new vitest case with a limit of 1 ms on macOS and Windows. On Linux every try ended in `BuildTimedOut`: 100 of 100 per limit in core, 50 of 50 per limit through napi's `build()` with `repoPath` (3.7.0). If the step case is unstable elsewhere, keep only the build case.
- A build that waits for another one under an install's own limits, with real processes: covered by core's tests of `BuildLimits::longest_wait` and by P1 (the limits reach the same `BuildRequest`); no extra test planned.

## 7. Open questions

None.
