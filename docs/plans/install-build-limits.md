# Time limits for the build of an install

Status: **released** in **3.8.0** (2026-12-27), with the [WP Rocket license](wp-rocket-license.md). The five assets match `checksums.txt`, and `apvm update` from 3.7.0 to 3.8.0 was tested, the refreshed skill included. Settles Q1 of [3.7.0-build-dedup](3.7.0-build-dedup.md#7-open-questions) and half of a row of [build-cancel-and-hardening §3](build-cancel-and-hardening.md#3-not-in-360) ("BC"; its rules, §2, stay in force). This file keeps the decisions, the rules for later changes, the limits, what is missing and what was not verified. The behavior is documented once, for users: [CLI](../../crates/cli/README.md#time-limits), [napi](../../crates/napi/README.md#time-limits) and [core](../../crates/core/README.md#time-limits-and-cancelling). Paths are under `crates/`.

## TL;DR

- **New:** `apvm wp install <PLUGIN> <GIT_REF> --build-timeout <SECS>` and `--build-step-timeout <SECS>`; napi `installBuild()` takes `buildTimeoutMs` and `buildStepTimeoutMs`; Rust `BuildPackageRequest::limits`.
- **Same meaning, range and defaults** as `apvm build --timeout`/`--step-timeout`: 1 h and 30 min, 1 to 86400 s (napi: 1 to 86400000 ms), no "off". Waiting for an identical build counts, and takes a quarter at most.
- **They limit the build only**, never the work on the sites. With `--zip` alone they are refused, as every build option is.
- **A stopped install names the option to raise**, instead of the detour over the cache.

## 1. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | Names and meaning: see TL;DR (names decided by the user). | `--timeout` already means something else in the `wp` commands (`wp run`, `site add`). |
| D2 | **Accepted with every build source**: registry reference, `release:` (step `download the release`), `--repo`, `--from-repo`, `--no-cache`; also beside `--zip` (they then limit the build only). **Refused with `--zip` alone**, by clap, exit 2 (`<PLUGIN>` missing). | Same rule as `--no-cache`, `--trust-fork`, …: an option that does nothing is refused, not ignored. |
| D3 | clap: `requires = "plugin"` together with `default_value_t`. | Tried with clap 4.6.10: a default does not trigger `requires`; a typed value does, even one equal to the default. So `--zip` alone goes on working. |
| D4 | **`--dry-run` accepts them and builds nothing.** The CLI opens the `--repo` clone also then, within the given limits. napi's `dryRun` opens nothing; the values are still checked. | As every build option. |
| D5 | **`--repo`:** both limits also bound opening the clone before the plan, on a clock of its own. | As `apvm build`; `open_within` takes the same `BuildLimits`. |
| D6 | **After a yes to `[y/N]`** the build starts with full limits again. The time your answers take, the plan and the apply never count. | Each attempt clones the same request (`ApvmPackager::attempt`); same as `apvm build`. |
| D7 | **Zero:** CLI and napi refuse it when reading the arguments. Rust callers get `Error::Config` (`invalid_input`) from `Apvm::install_build` **before any site is contacted** (`BuildLimits::check`). `None` stays "no limit", for Rust callers only. | `Apvm::build` checks too, but only after every site was planned. |
| D8 | **Maximum:** 86400 s; `limit_option` then gives `None`, so no advice that cannot be followed. A step limit above the build limit is allowed. | BC D8. |
| D9 | **A stopped build gives one line:** `advice: raise the limit with --build-step-timeout <SECS>` (or `--build-timeout`), on stderr and as a `hint` notice with `--json`. Until 3.7.0 two lines described detours (put it in the cache first; install the zip). The error itself stays as it is, without an option in it. | Same words as `apvm build --json`. |
| D10 | **A `--repo` clone not opened in time** says `advice: the --repo directory did not answer in time; check its disk or network mount`, then the line of D9. | The limit can now be a short one the user typed, so the disk is no longer the only possible cause. The disk stays first: at the default 30 min it is the likely one. |
| D11 | **Run log:** the `build:` line has ` build-timeout <T>` and/or ` build-step-timeout <T>`, each only if it differs from its default, after ` repo '…'` and before ` license '…'`. `<T>` as in the error (`2 h`, `90 min`, `1500 ms`; `none` for a Rust caller's `None`). | The line records every input of the build; nothing changes for a run without the options. |
| D12 | **No new `--json` field, no new text in the plan** (`Source …` line). | `apvm build` does not show its limits either. The error names the one reached. |
| D13 | napi: refused values **reject** with `InvalidArg` (`build()` throws synchronously on a wrong type): `apvm.installBuild(): ` + the shared range message, or `` `options.buildTimeoutMs` must be a number, got a string ``. `null` and `undefined` are the default. `err.timeoutMs` and `err.step` keep their names: they describe the error, not the option. | `installBuild()` reads its options itself (`Fields`) and rejects for all of them. |
| D14 | The option names are a parameter of the shared helpers: `LimitOptions` (CLI, `build/approval.rs`), `LimitNames` (napi, `types.rs`). | One place for range, message and advice; `build` and the install cannot drift apart. |

**Compatibility:** without the options only the advice of D9 and D10 differs from 3.7.0. Scripts that matched the old `advice:` lines or `hint`s must change; the codes stayed.

## 2. Rules for later changes

- **A limit is checked before any site is contacted** (D7), and the `build:` log line is written from the same request the build uses, so the two cannot differ.
- **napi:** read a limit with `fields.number`, never `fields.integer`: that allows 0 and words the range differently.
- **Tests:** never check *which* step a short limit stopped: on a slow machine an earlier one is. The paused clock where no real process is needed.

## 3. Later, if wanted

Cancelling an install (`signal` on `installBuild()`). Possible for the part before the apply (dropping `Build::make`'s future stops the build), but it needs a rule for a site that is already changing (BC §3).

## 4. Remaining risks

| Risk | Mitigation |
|---|---|
| A limit typed too short stops a healthy build | It is stopped before any site is locked; the error and the advice name the limit and its option |
| Someone takes `--build-timeout` for a limit of the whole install | The help, the READMEs and the skill say "the build only" |

## 5. Not verified

- A stopped `installBuild()` on Windows: its tests with real builds run on Linux and macOS only.
- A build that waits for another one under an install's own limits, with real processes: covered by core's tests of `BuildLimits::longest_wait`, and the limits reach the same `BuildRequest`.

## 6. Phases

Done: P1 (core: `BuildPackageRequest::limits`), P2A (CLI), P2B (napi).

### P3 — Release 3.8.0

The one release phase for this plan and the license plan (its P7). **Released 2026-12-27 (UTC)**, notes published in the [GitHub release](https://github.com/wp-media/automation-plugin-version-manager/releases/tag/v3.8.0). Gate before the tag, also for later releases: the `apvm-cli` skill matches exactly the version being released (the `--help` of every command against the skill, in both directions, then every change since the last tag); a later code change repeats it.
