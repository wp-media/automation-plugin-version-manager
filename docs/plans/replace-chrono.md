# Replace chrono

Status: **planned** for **3.9.0**.

## TL;DR

- **Why:** chrono is officially unmaintained (RUSTSEC-2026-0543). There is no known vulnerability. It is the only open advisory of our lockfile; after this plan there is none.
- **What:** octocrab 0.54 → 0.55, which itself moved from chrono to `jiff`, and our own few uses of chrono → `jiff`. chrono then leaves the dependency tree completely.
- **For users nothing changes:** same `--json`, text, Node.js values, cache and files; 3.8.0 and 3.9.0 read each other's files. Only exception: cached builds dated outside the years 0 to 9999 (R3), which takes a broken clock or file system.
- **For Rust callers** some public types change (`DateTime<Utc>` → `Timestamp`); told in the release notes.
- **How:** first golden tests that pin today's formats, then four small replacements proven against them.

## 1. Facts

Checked on 2026-12-27.

| Fact | Source |
|---|---|
| RUSTSEC-2026-0543 (2026-09-14): "The chrono crate is unmaintained; all versions are affected"; `informational = "unmaintained"`, `patched = []`. Alternatives named: `jiff`, `time` | rustsec/advisory-db, `crates/chrono/` |
| chrono's README says "deprecated and no longer maintained" and recommends jiff "(or time)". 0.4.46 (2026-12-10) is no way out: the advisory covers all versions | chronotope/chrono, #1768 |
| The lockfile (318 packages) compared with the whole advisory database: chrono is the **only** affected package. With P1–P3 applied to a copy of the manifests: **313 packages**, no chrono on any target (`cargo tree --target all -i chrono`). Out: chrono, `iana-time-zone*`, `android_system_properties`, five `windows-*`. In: `jiff`, `jiff-core`, `jiff-static`, `portable-atomic-util` (of the last two, neither is compiled on Linux x64) | own script; `cargo update`, `cargo tree` |
| octocrab 0.54.9 needs chrono, no feature turns it off. **0.55.0** (2026-12-02) replaced it with `jiff = "1.0"` (features `std`, `serde`, `js`); latest 0.55.6 (2026-12-18), MSRV 1.85 | its changelog and `Cargo.toml` |
| apvm reads no date from octocrab. The model fields, methods and error fields `github/client.rs` and `error.rs` use are the same in 0.55.6. Other changes: models are `#[non_exhaustive]` (apvm builds them only from JSON), and a header set twice is sent once. Retry and authentication logic are the same | source diff 0.54.9 ↔ 0.55.6 |
| **P1–P3 work:** done in a throwaway copy on Linux x64. It compiles, octocrab 0.55.6 needs no code change, all 5,286 Rust tests pass, chrono is gone, and 3.8.0 and the copy report the same on one shared cache | the plan's audit, 2026-12-27; test log read |
| **jiff 1.1.1** (2026-12-08): stable 1.x, MSRV 1.85 (ours 1.97), 201 M downloads in 90 days. `time` 0.3.55: maintained, still pre-1.0 | crates.io |
| Our crates are not on crates.io; Rust callers can only use them from git. 3.5.0 already changed a public dependency type in a minor release (rusqlite 0.40 → 0.43, in `apvm_storage::Error::Database`); release notes list such changes under "Rust library users" | crates.io 404; `v3.4.0`/`v3.5.0` manifests; release notes |

### Where chrono is used

| Place | Use | Persisted or public |
|---|---|---|
| `storage/src/db/mod.rs` `to_ms`, `from_ms` | time ↔ epoch milliseconds | **Database:** `INTEGER` columns. Library-independent; the schema does not change |
| `storage/src/{types,maintenance}.rs` | fields and arguments `DateTime<Utc>`: `BuildMetadata`, `ReleaseMetadata`, `SourceLink`, `StoredBuild`, `StoredRelease`, `UsageReport`, `CleanOptions`, `clear_older_than` | Public Rust API |
| `storage/src/{store,release,lookup,maintenance}.rs` | "now"; the time of a build directory (`scan_builds`); the name `apvm.db.corrupt-<ms>` | File name: a number |
| `core/src/maintenance.rs` | `parse_duration` → `chrono::Duration`, `CleanRequest::to_options(now)`, `cutoff` | Public Rust API; error texts |
| `cli/src/update_check.rs` | `~/.apvm/update-check.json`, field `last_check` | **File**, RFC 3339 with `Z`, up to 9 digits |
| `cli/src/commands/cache/json.rs` | `cache info --json`: `oldest_build`, `newest_build` | **Contract**, ends in `Z` |
| `napi/src/cache_types.rs` | `oldestBuild`, `newestBuild` | **Contract**, ends in `+00:00` |

Run logs and lock files do not use chrono (`sites/src/progress/log_file.rs` has its own small code; it stays).

### Experiment: chrono 0.4.45 against jiff 1.1.1

Program: `chrono-work/exp/src/main.rs` in the planner's scratch folder.

| Question | Result |
|---|---|
| Text of a time | chrono writes 0, 3, 6 or 9 digits. **jiff cuts trailing zeros** (`.120Z` → `.12Z`): 10 % of random millisecond values differ. With the digits chosen as in §3: 3 M millisecond and 3 M nanosecond values of the years 0–9999, `Z` and `+00:00`: **no difference** |
| Milliseconds before 1970 | jiff's `as_millisecond()` rounds towards zero, chrono down: differs for part-milliseconds. With `div_euclid`: no difference in 3 M values |
| Range | chrono: years −262143 to +262142. jiff: `-9999-01-02T01:59:59Z` to `9999-12-30T22:00:00.999999999Z` |
| Years below 0 | `-0001-…` (chrono), `-000001-…` (jiff) |
| `update-check.json` | 3 M values written by either library and read by the other: all equal |
| Reading other spellings | Same: offsets, `+0000`, a space for `T`, lower case, no offset (refused), wrong dates (refused). Only chrono reads: more than 9 digits, spaces around, `2026-1-2`, years beyond jiff's range. Only jiff: no seconds, `+00`, `,5`, `[UTC]`. `:60` becomes `:59`. apvm never wrote any of these |
| A file time beyond the range | chrono's `From<SystemTime>` **panics** beyond year 262142; jiff returns an error |
| Ages (`--older-than`) | Rule of D5 against today's chain: 4 M random amounts and units: same accepted and refused, same cutoff, or jiff's minimum where today's cutoff lies before it |

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | **jiff 1.1.1**, `default-features = false`, features `std`, `serde` | octocrab 0.55 brings it anyway, with these features: no extra package. Stable 1.x, named first by the advisory. No time zone data: everything is UTC |
| D2 | **Public times are `jiff::Timestamp`**, re-exported as `apvm_storage::Timestamp` and `apvm_core::maintenance::Timestamp` | Callers, core and napi need no jiff dependency of their own, and cannot pick another version |
| D3 | **Two functions in `apvm-storage` write times** (§3). Never `Display`, `to_string()` or serde of a `Timestamp` for anything a user or script reads | jiff's own form differs (trailing zeros) |
| D4 | **`update-check.json` uses jiff's serde** | Both versions read both forms. Not a contract |
| D5 | **`parse_duration` returns `std::time::Duration`**; the age limit stays where it is today (`EARLIEST_MS`), a cutoff before jiff's minimum becomes that minimum | An age is never negative; no library type in the API. Else `--older-than 999999w`, today "nothing to remove", became an error |
| D6 | **A stored time outside jiff's range is "corrupt stored metadata"**, as one outside chrono's is today | See R3 |
| D7 | **Minor release 3.9.0** | As 3.5.0 (§1). CLI and Node.js do not change |

### Alternatives, not taken

| Alternative | Why not |
|---|---|
| Do nothing | No harm today, but no fix will ever come, and every audit reports it |
| Only octocrab, or only our code | chrono and its advisory stay |
| `time` | Would work, and is in the lockfile too (octocrab → `jsonwebtoken` → `simple_asn1`), so neither choice adds a package. But still pre-1.0, and chrono's author recommends jiff first |
| `std` plus our own code | Our own formatter and parser to maintain, although jiff is there anyway. `SystemTime` on Windows starts in 1601 |
| Ignore entry for the advisory | We run no audit tool; it hides the fact only from ourselves |
| Move the date code of `log_file.rs` to jiff | Works, tested, and `apvm-sites` has no reason for the dependency |

## 3. The code to write

`crates/storage/src/time.rs` (new; `mod time;`, `pub use time::{rfc3339, rfc3339_with_offset};`, `pub use jiff::Timestamp;` in `lib.rs`; rustdoc with arguments and return value on each function, private ones too):

```rust
/// Digits of the fraction: none for a whole second, else 3, 6 or 9.
fn fraction_digits(at: Timestamp) -> u8 {
    match at.subsec_nanosecond() {          // negative before 1970; `%` is fine with that
        0 => 0,
        nanos if nanos % 1_000_000 == 0 => 3,
        nanos if nanos % 1_000 == 0 => 6,
        _ => 9,
    }
}
fn printer(at: Timestamp) -> DateTimePrinter { DateTimePrinter::new().precision(Some(fraction_digits(at))) }
/// `2026-10-09T10:22:31.120Z`
pub fn rfc3339(at: Timestamp) -> String { printer(at).timestamp_to_string(&at) }
/// `2026-10-09T10:22:31.120+00:00`
pub fn rfc3339_with_offset(at: Timestamp) -> String { printer(at).timestamp_with_offset_to_string(&at, Offset::UTC) }
```

`db/mod.rs`:

- `to_ms`: `at.as_nanosecond().div_euclid(1_000_000)` as `i64`. The conversion cannot fail in jiff's range; use `i64::try_from(…).unwrap_or(i64::MAX)` with a comment, no `unwrap`, no `as`.
- `from_ms`: `Timestamp::from_millisecond(ms)`, error mapped to the **same** `Error::Data` text (jiff's own text is not shown).

`core/src/maintenance.rs`:

```rust
/// The earliest instant an age may reach back to: -262143-01-01T00:00:00Z, in Unix milliseconds.
const EARLIEST_MS: i64 = -8_334_601_228_800_000;
```

- `parse_duration`: grammar and texts as they are. Seconds = amount × 60, 3600, 86400 or 604800 with `checked_mul`; more than `i64::MAX / 1000` seconds (chrono's limit) is `out of range`.
- `cutoff`: if `now` in milliseconds minus the age in milliseconds (`checked_sub`) is below `EARLIEST_MS`: today's `'<spec>' is out of range`. Else `now.checked_sub(age).unwrap_or(Timestamp::MIN)`.

## 4. Risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | A format changes unseen: today's samples replace times by `<TIME>`, the other tests use whole seconds only | P1 pins exact texts, with trailing zeros, before anything else changes. Its tests name no chrono type, so P2B–P3 pass them **unchanged** |
| R2 | octocrab 0.55 behaves differently | It compiles and passes the fake-GitHub tests without a change (§1). P2A comes early, alone, with real calls (§7) |
| R3 | **Stored times outside jiff's range** (before -9999-01-02 or after 9999-12-30) are no longer readable: a build with one is never a hit and cannot be cached again, `cache info` fails with `corrupt stored metadata`. Years below 0 print with six digits (`-000001-…` instead of `-0001-…`) | Accepted: only a broken clock or file system writes such times (`repair` takes a build directory's time). As today for times outside chrono's range, `cache repair` finds the record and rebuilds the index: it re-indexes **builds only**, cached releases are downloaded again when needed. `cache clear` works too. From P3 on `repair` stores no such time, and no longer panics on one beyond year 262142 |
| R4 | Rust callers must change code | Release notes text (P3). The compiler finds every place |
| R5 | A later change prints a `Timestamp` directly | D3 in the docs of `time.rs`; the golden tests |
| R6 | octocrab 0.55.6 and jiff 1.1.1 are weeks old | Exact versions in `Cargo.lock`. Take a newer patch release only if its changelog is read |
| R7 | Collision with the parallel plan (`apvm license edit/show`, default license) | It touches `cli/src/commands/license`, `core/src/license`, napi's license code and the skill; this plan none of them. Shared: `Cargo.lock` and READMEs at most (other sections). `crates/napi/Cargo.toml` changes here in P3 (one line) |

## 5. Stack

Rust ≥ 1.97, edition 2024. **jiff 1.1.1**, **octocrab 0.55.6**. Everything else as in `Cargo.lock`: update only the named packages (`cargo update -p <name>`), never all.

## 6. Phases

| Phase | Depends on | Parallel with | Effort | Difficulty |
|---|---|---|---|---|
| P1 golden tests | – | – | S | easy |
| P2A octocrab | P1 | P2C | XS | easy |
| P2B update check | P2A (`Cargo.toml`, lock) | P2C | XS | easy |
| P2C ages | P1 | P2A, P2B | S | medium |
| P3 the cache | P2A–P2C | – | M | medium |

All are independent of the license plan. Every phase ends with the validation suite of AGENTS.md (`fmt`, `clippy`, `test`, `doc`), with throwaway `APVM_*` paths.

**Existing tests:** where a phase changes a type, tests that name the old type must be translated (same values, same assertions); say so in the commit message. The golden tests of P1 must not change.

### P1. Golden tests (tests only)

**Goal:** today's texts and limits are pinned against chrono. **Rule:** no chrono type, trait or function in these tests: values go in as integers through SQL, as file text or as argument strings, and come out as text.

Values for the CLI and napi tests (`Z` for the CLI, `+00:00` for napi):

| ms | Text without the offset |
|---|---|
| `0` | `1970-01-01T00:00:00` |
| `-1` | `1969-12-31T23:59:59.999` |
| `951782400000` | `2000-02-29T00:00:00` |
| `1791541351000` | `2026-10-09T10:22:31` |
| `1791541351100` | `2026-10-09T10:22:31.100` |
| `1791541351120` | `2026-10-09T10:22:31.120` |
| `1791541351123` | `2026-10-09T10:22:31.123` |
| `253402207200999` | `9999-12-30T22:00:00.999` |
| `-62167219200000` | `0000-01-01T00:00:00` |

| File | Tests |
|---|---|
| `cli/src/commands/cache/json/tests.rs` | Each row: `Cache::seeded()`, `UPDATE builds SET built_at_ms = ?1` through `rusqlite` (as `clear_empties_a_cache_whose_rows_cannot_be_read_back`), `CacheAction::Info`: `oldest_build` and `newest_build` are exactly the text. One test with two different values in the two builds (`-1` and `1791541351120`): each in its field |
| `napi/src/cache_types.rs` | The same rows: store a build in a temp `ArtifactStore`, set the column, reopen, `JsCacheUsage::new(dir, Some(store.usage()?))` |
| `storage/tests/integration.rs` | (1) `built_at_ms = i64::MAX`: `usage()` fails with a text that contains `stored timestamp 9223372036854775807ms is out of range`. (2) `#[cfg(unix)]`: `repair` of a store without its database takes the build directory's time, rounded **down**: mtime `UNIX_EPOCH + 1_791_541_351.123_999_999 s` → row `1791541351123`; `UNIX_EPOCH − 1.000_5 s` → row `-1001`. Set it with `File::open(dir)?.set_modified(…)` after the last file is written; read the column with `rusqlite` |
| `core/src/maintenance.rs` | Through `CacheMaintenance::clean` on a seeded cache, `dry_run`: with `last_used_at_ms` set to eight days ago (from `SystemTime`), `7d` finds the build and `9d` does not; `0m` finds it. Accepted, removing nothing: `626000w`, `999999w`, `13783000w`. Refused with `Error::Config` whose message is exactly `'<spec>' is out of range`: `13785000w`, `100000000w`, `153722867280912m`, `153722867280913m`, `9223372036854775807m`; and `'99999999999999999999d' has an invalid amount` |
| `cli/src/update_check.rs` | `load_state` then `save_state` of a file with `"last_check": "2026-12-27T08:14:00.123456789Z"` and `"latest_version": "3.8.0"` gives the same bytes (two spaces of indentation, no line end at the end); so does one with `…:00Z`. These load with a `last_check` equal to that instant (compare through `serde_json::to_value` of the state): `…:00.120Z` and `…:00.12Z` give the **same** state, so do `10:14:00+02:00` and `08:14:00Z`. No offset, `""`, a number: the default state. **No** golden text for a written `.120Z`: D4 |

`13783000w` and `13785000w` enclose the limit to about 38 years. It moves with the clock: the first is accepted since 2013, the second is refused until 2051; say so in a comment. P3 pins `EARLIEST_MS` exactly, with a fixed `now`.

The case `…:00.12Z` also proves that 3.8.0's reader takes what 3.9.0 will write.

**Done:** all pass on unchanged code. As a check that they are not ornamental: change `to_rfc3339()` in napi to `to_rfc3339_opts(Nanos, false)` once, see the test fail, undo.

### P2A. octocrab 0.55

**Goal:** octocrab no longer brings chrono. **Files:** `Cargo.toml` (`octocrab = "0.55"`, comment `0.55.x`), `Cargo.lock` (`cargo update -p octocrab`; expect 0.55.6 or a newer patch, plus the four jiff packages), the `docs.rs/octocrab/0.54` links in `core/src/github/client.rs`, `core/README.md` (2), `napi/README.md` (1), `README.md` (2, and the version column). Old plans keep theirs.

- No other code change is needed (§1).
- `cargo tree -d`: no second `reqwest`, `hyper` or `rustls`.

**Done:** suite green; `cargo tree -i chrono` lists only our crates. By hand against the real GitHub with throwaway paths (not done by the audit): a public PR, a commit and a release resolve; a PR that does not exist gives the same text as 3.8.0 (compare both binaries).

### P2B. The update check

**Goal:** `update_check.rs` uses jiff. **Files:** `Cargo.toml` (`jiff = { version = "1.1.1", default-features = false, features = ["std", "serde"] }`, with a comment: docs link, UTC only so no time zone features, same version as octocrab's), `Cargo.lock`, `cli/Cargo.toml` (add jiff; chrono stays until P3), `cli/src/update_check.rs`, `cli/README.md` (row jiff "Update-notifier timestamps").

- `last_check: Option<Timestamp>`; `is_due(Option<Timestamp>, Timestamp, SignedDuration)` with `now.duration_since(prev)`; `SignedDuration::from_hours(CHECK_INTERVAL_HOURS)`; `Timestamp::now()`.
- The rule stays: due from exactly one interval on, and due when the stored time is in the future.
- Known and accepted: a file with a time jiff cannot read (§1) counts as empty: one extra check, then it is right again.

**Done:** P1 tests unchanged and green. By hand, on a terminal (`script -qec`) with a throwaway `HOME`: the released 3.8.0 runs `list` with a file written by this version (`last_check` = now, `latest_version` `99.0.0`): it shows the notice and leaves the file untouched, i.e. it could read it. The same the other way round.

### P2C. Ages without a chrono type

**Goal:** `parse_duration` returns `std::time::Duration` (§3, D5). **File:** `core/src/maintenance.rs` only.

- `cutoff` still gets and returns `DateTime<Utc>` here: convert with `chrono::Duration::from_std`, error → the same `out of range`. `EARLIEST_MS` comes in P3.
- Tests: `Duration::from_mins(45)`, `from_hours(12)`, and `from_secs(30 * 86_400)` (`from_days` is unstable in Rust 1.100). Add: `153722867280912m` parses, `153722867280913m` does not (chrono's limit); `0m` is zero.

**Done:** suite green, P1 tests unchanged.

### P3. The cache, and chrono out

**Goal:** no chrono in the repository's manifests and lockfile. One phase, because the public types of `apvm-storage` do not compile half-changed. About 20 files, most with one or two changed lines. **One commit:** with storage alone the workspace does not build.

| Files | Change |
|---|---|
| `storage/src/time.rs` (new), `lib.rs` | §3, with unit tests: all rows of P1's table in both forms, 6 and 9 digits, `100 ns`, a part-second before 1970, `Timestamp::MIN` and `MAX` do not panic |
| `storage/src/db/mod.rs` | `to_ms`, `from_ms` (§3). Tests: P1's values there and back; −0.5 ms → `-1`; `253402207201000` and `-377705023201001` refused, the values next to them accepted |
| `storage/src/{types,store,release,lookup,maintenance}.rs` | `DateTime<Utc>` → `Timestamp`, `Utc::now()` → `Timestamp::now()`. `quarantine_target`: `db::to_ms(Timestamp::now())`. `scan_builds`: a pure helper `build_time(modified: SystemTime, now: Timestamp) -> Timestamp`, `Timestamp::try_from(modified)` or else `now`; an unreadable time stays "now". Unit tests: a normal time and one before 1970 are kept; `UNIX_EPOCH.checked_add(Duration::from_secs(316_516_204_800))` (year 12000) gives `now`. No test with a real directory: ext4 cannot store that time |
| `storage/tests/{integration,legacy_store}.rs` | `Utc::now() - Duration::days(n)` → `Timestamp::now() - Duration::from_hours(24 * n)` (std; for one day `from_hours(24)`, as clippy refuses `24 * 1`); `fixture_time()` parses `2026-11-01T12:00:00Z`. The fixture stores stay as they are |
| `core/src/maintenance.rs` | `Timestamp` in `to_options` and `cutoff`, `EARLIEST_MS` (§3); re-export `Timestamp`. Unit test of `cutoff` with a fixed `now`: exactly at `EARLIEST_MS` accepted (gives `Timestamp::MIN`), one second more refused. The test comment that names chrono: say "the earliest instant" |
| `core/src/commands/build/cache_key_tests.rs` | `last_used()`: return `Timestamp` instead of `SystemTime` (`build.last_used_at`, no `.into()`: jiff has only `TryFrom`); drop the import if unused |
| `cli/src/commands/cache/json.rs`, `json/tests.rs` | `oldest_build`, `newest_build`: `Option<String>`, made with `apvm_storage::rfc3339`. Tests parse with `Timestamp` |
| `napi/src/cache_types.rs` | `apvm_storage::rfc3339_with_offset`; the test helper parses with `Timestamp` |
| `Cargo.toml`, `{core,cli,napi,storage}/Cargo.toml`, `Cargo.lock` | Remove every `chrono` line (in `storage` also the one under dev-dependencies); add `jiff` to `storage`; `cli` keeps its own from P2B. In `core` and `napi` nothing takes chrono's place |
| `README.md`, `{core,cli,storage}/README.md` | Dependency rows: chrono → jiff 1.1 where the crate depends on it, else remove (core). Storage README: "exposed as `Timestamp`", the example (`apvm_storage::Timestamp::now() - std::time::Duration::from_hours(30 * 24)`), and D3 in one sentence |

Not touched: the skill, `--help`, `index.d.ts`, the samples in `cli_json/`. If one of them changes, something is wrong.

**Done:**

- P1 tests unchanged and green; suite, napi tests (`npm test`) green on Linux, macOS and Windows in CI.
- `cargo tree --target all -i chrono` finds nothing; `grep -rniw chrono` finds only history (`docs/plans`).
- With the released 3.8.0 and this build on **one** throwaway cache: 3.8.0 fills it, this build's `cache info --json` equals 3.8.0's byte for byte; this build adds and cleans, 3.8.0 reads, verifies (`--checksum`) and reports the same again.
- `cargo audit` if available, else a comparison with the advisory database: no finding.
- Text for the release notes: *"apvm no longer uses the unmaintained library chrono (RUSTSEC-2026-0543); nothing changes in use. **Rust library users:** times in `apvm_storage` and `apvm_core::maintenance` are `Timestamp` (jiff 1.x, re-exported) instead of `chrono::DateTime<Utc>`; `parse_duration` returns `std::time::Duration`; `apvm_core::Error::GitHub` holds the error of octocrab 0.55."*
- This file: phases removed, facts and D3, D5, D6, R3 kept.

The version bump and the release are one common step with the license plan, after both.

## 7. Not verified

- A successful answer of the real GitHub (PR, commit, release) through octocrab 0.55.6: P2A.
- macOS and Windows, and `npm test` with the built addon: CI, in P3.
- Effect on binary size and build time.
- That nobody uses our Rust crates from git.

## 8. Later, if wanted

A CI job that compares the lockfile with the advisory database (`cargo deny check advisories`), so the next unmaintained package is seen without an audit.
