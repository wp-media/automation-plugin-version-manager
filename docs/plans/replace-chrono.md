# Replace chrono

Status: **released** in **3.9.0** (2026-12-27), with [`apvm license edit`, `show` and the default license](license-edit-show-default.md). The five assets match `checksums.txt`, and `apvm update` from 3.8.0 to 3.9.0 was tested. This file keeps the facts and decisions, the rules in the code, the risks and what was not verified. Paths are under `crates/`.

## TL;DR

- **Why:** chrono is officially unmaintained (RUSTSEC-2026-0543). There is no known vulnerability. It was the only open advisory of our lockfile; now there is none.
- **What:** octocrab 0.54 → 0.55, which itself moved from chrono to `jiff`, and our own few uses of chrono → `jiff`. chrono is in no manifest and not in the lockfile.
- **For users nothing changes:** same `--json`, text, Node.js values, cache and files; 3.8.0 and 3.9.0 read each other's files. Only exception: cached builds dated outside the years 0 to 9999 (R3), which takes a broken clock or file system.
- **For Rust callers** some public types change (`DateTime<Utc>` → `Timestamp`); told in the release notes.
- **How:** golden tests pin the formats of 3.8.0 (§3); every replacement passed them unchanged.

## 1. Facts

Checked on 2026-12-27.

| Fact | Source |
|---|---|
| RUSTSEC-2026-0543 (2026-09-14): "The chrono crate is unmaintained; all versions are affected"; `informational = "unmaintained"`, `patched = []`. Alternatives named: `jiff`, `time` | rustsec/advisory-db, `crates/chrono/` |
| chrono's README says "deprecated and no longer maintained" and recommends jiff "(or time)". 0.4.46 (2026-12-10) is no way out: the advisory covers all versions | chronotope/chrono, #1768 |
| The lockfile compared with the whole advisory database: chrono was the **only** affected package, now there is none (322 → 313 packages). Out: chrono, `iana-time-zone*`, `android_system_properties`, five `windows-*`. In: `jiff`, `jiff-core`, `jiff-static`, `portable-atomic-util` (of the last two, neither is compiled on Linux x64) | OSV's crates.io data of 2026-12-27; `cargo tree --target all -i chrono` |
| octocrab 0.54.9 needs chrono, no feature turns it off. **0.55.0** (2026-12-02) replaced it with `jiff = "1.0"` (features `std`, `serde`, `js`); latest 0.55.6 (2026-12-18), MSRV 1.85 | its changelog and `Cargo.toml` |
| apvm reads no date from octocrab. The model fields, methods and error fields `github/client.rs` and `error.rs` use are the same in 0.55.6. Other changes: models are `#[non_exhaustive]` (apvm builds them only from JSON), and a header set twice is sent once. Retry and authentication logic are the same | source diff 0.54.9 ↔ 0.55.6 |
| **3.8.0 and 3.9.0 in turn on one cache**, filled by real builds of a stand-in for Imagify: each serves the other's builds; `cache info`, `verify --checksum` and `clean --older-than … --dry-run` (limits and errors too) are the same byte for byte, also after 3.9.0 cleaned, collected and repaired, and for all golden times. After R3's case `cache repair` works as described there. They also read each other's `update-check.json` | run with the released 3.8.0 |
| **octocrab 0.55.6 against the real GitHub**, without a token: a public PR, a commit, a PR that does not exist (same output as 3.8.0), a release with its asset list and a download | run by hand |
| **jiff 1.1.1** (2026-12-08): stable 1.x, MSRV 1.85 (ours 1.97), 201 M downloads in 90 days. `time` 0.3.55: maintained, still pre-1.0 | crates.io |
| Our crates are not on crates.io; Rust callers can only use them from git. 3.5.0 already changed a public dependency type in a minor release (rusqlite 0.40 → 0.43, in `apvm_storage::Error::Database`); release notes list such changes under "Rust library users" | crates.io 404; `v3.4.0`/`v3.5.0` manifests; release notes |

### Where chrono was used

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

| Question | Result |
|---|---|
| Text of a time | chrono writes 0, 3, 6 or 9 digits. **jiff cuts trailing zeros** (`.120Z` → `.12Z`): 10 % of random millisecond values differ. With the digits chosen as `rfc3339` does (§3): 3 M millisecond and 3 M nanosecond values of the years 0–9999, `Z` and `+00:00`: **no difference** |
| Milliseconds before 1970 | jiff's `as_millisecond()` rounds towards zero, chrono down: differs for part-milliseconds. With `div_euclid`: no difference in 3 M values |
| Range | chrono: years −262143 to +262142. jiff: `-9999-01-02T01:59:59Z` to `9999-12-30T22:00:00.999999999Z` |
| Years below 0 | `-0001-…` (chrono), `-000001-…` (jiff) |
| `update-check.json` | 3 M values written by either library and read by the other: all equal |
| Reading other spellings | Same: offsets, `+0000`, a space for `T`, lower case, no offset (refused), wrong dates (refused). Only chrono reads: more than 9 digits, spaces around, `2026-1-2`, years beyond jiff's range. Only jiff: no seconds, `+00`, `,5`, `[UTC]`. `:60` becomes `:59`. apvm never wrote any of these |
| A file time beyond the range | chrono's `From<SystemTime>` **panics** beyond year 262142; jiff returns an error |
| Ages (`--older-than`) | Rule of D5 against 3.8.0's: 4 M random amounts and units: same accepted and refused, same cutoff, or jiff's minimum where 3.8.0's lies before it |

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | **jiff 1.1.1**, `default-features = false`, features `std`, `serde` | octocrab 0.55 brings it anyway, with these features: no extra package. Stable 1.x, named first by the advisory. No time zone data: everything is UTC |
| D2 | **Public times are `jiff::Timestamp`**, re-exported as `apvm_storage::Timestamp` and `apvm_core::maintenance::Timestamp` | Callers, core and napi need no jiff dependency of their own, and cannot pick another version |
| D3 | **Two functions in `apvm-storage` write times** (§3). Never `Display`, `to_string()` or serde of a `Timestamp` for anything a user or script reads | jiff's own form differs (trailing zeros) |
| D4 | **`update-check.json` uses jiff's serde** | Both versions read both forms. Not a contract |
| D5 | **`parse_duration` returns `std::time::Duration`**; the age limit stays where it was (`EARLIEST_MS`), a cutoff before jiff's minimum becomes that minimum | An age is never negative; no library type in the API. Else `--older-than 999999w`, "nothing to remove" in 3.8.0, became an error |
| D6 | **A stored time outside jiff's range is "corrupt stored metadata"**, as one outside chrono's was | See R3 |
| D7 | **Minor release 3.9.0** | As 3.5.0 (§1). CLI and Node.js do not change |

### Alternatives, not taken

| Alternative | Why not |
|---|---|
| Do nothing | No harm yet, but no fix will ever come, and every audit reports it |
| Only octocrab, or only our code | chrono and its advisory stay |
| `time` | Would work, and is in the lockfile too (octocrab → `jsonwebtoken` → `simple_asn1`), so neither choice adds a package. But still pre-1.0, and chrono's author recommends jiff first |
| `std` plus our own code | Our own formatter and parser to maintain, although jiff is there anyway. `SystemTime` on Windows starts in 1601 |
| Ignore entry for the advisory | We run no audit tool; it hides the fact only from ourselves |
| Move the date code of `log_file.rs` to jiff | Works, tested, and `apvm-sites` has no reason for the dependency |

## 3. Rules for later changes

| Rule | Where |
|---|---|
| A time a user or script reads is written by `rfc3339` (`Z`) or `rfc3339_with_offset` (`+00:00`): 0, 3, 6 or 9 digits, trailing zeros kept | `storage/src/time.rs` |
| Milliseconds are rounded down, before 1970 too (`div_euclid`; jiff's `as_millisecond` rounds towards zero) | `to_ms` in `storage/src/db/mod.rs` |
| A stored time outside `Timestamp`'s range is corrupt metadata: `stored timestamp <ms>ms is out of range`, never jiff's own text | `from_ms`, same file |
| `repair` takes the time of a build directory, or "now" if it is outside the range | `build_time` in `storage/src/maintenance.rs` |
| An age may reach back to `EARLIEST_MS` (-262143-01-01T00:00:00Z, chrono's first instant); a cutoff before `Timestamp::MIN` becomes that | `cutoff` in `core/src/maintenance.rs` |
| Nothing a user or script reads is written by `Display`, `to_string()` or serde of a `Timestamp` (D3) | docs of `time.rs` |

**The golden tests pin the texts and limits of released versions and name no date library. A change to one of them means a format changed.**

| File | Tests |
|---|---|
| `cli/src/commands/cache/json/tests.rs`, `napi/src/cache_types.rs` | those over `GOLDEN_TIMES`: no fraction or 3 digits, trailing zeros, before 1970, a leap day, the year 0, the last hours of jiff's range; `Z` and `+00:00` |
| `storage/tests/integration.rs` | `a_stored_time_out_of_range_is_corrupt_metadata_that_names_the_value`, `repair_rounds_the_time_of_a_build_directory_down_to_the_millisecond` (Unix), `the_copy_of_a_corrupt_database_is_named_after_the_time_in_milliseconds` |
| `core/src/maintenance.rs` | `an_age_finds_exactly_the_builds_unused_for_longer`, `an_age_may_reach_back_to_the_earliest_instant_and_no_further`, `cutoff_reaches_back_to_the_earliest_instant_and_no_further` |
| `cli/src/update_check.rs` | `a_state_file_is_written_back_byte_for_byte`, `every_spelling_of_an_instant_loads_as_that_instant`, `a_last_check_that_is_no_instant_loads_as_the_default_state`. A written `.120Z` is not pinned: D4 |

## 4. Remaining risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | A later change prints a `Timestamp` directly, or changes a format unseen (the samples in `cli_json/` replace times by `<TIME>`) | D3 in the docs of `time.rs`; the golden tests |
| R3 | **Stored times outside jiff's range** (before -9999-01-02 or after 9999-12-30) are no longer readable: a build with one is never a hit and cannot be cached again, `cache info` fails with `corrupt stored metadata`. Years below 0 print with six digits (`-000001-…` instead of `-0001-…`) | Accepted: only a broken clock or file system writes such times (`repair` takes a build directory's time). As 3.8.0 for times outside chrono's range, `cache repair` finds the record and rebuilds the index: it re-indexes **builds only**, cached releases are downloaded again when needed. `cache clear` works too. `repair` itself stores no such time any more, and no longer panics on one beyond year 262142. Accepted too: a system clock past 9999-12-30T22:00Z makes `cache clean` and `cache repair` panic (jiff's "now"), and leaves a build uncached |
| R6 | octocrab 0.55.6 and jiff 1.1.1 are weeks old | Exact versions in `Cargo.lock`. Take a newer patch release only if its changelog is read |

Accepted too: an `update-check.json` with a time jiff cannot read counts as empty, which costs one extra check.

## 5. Not verified

- octocrab 0.55.6 with a token against the real GitHub (private repositories, `release:` of BackWPup). Tests with a local fake pin that the token is sent once, and not to another host after a redirect.
- The two versions side by side on one cache, on macOS and Windows: done on Linux only.
- Effect on binary size and build time.
- That nobody uses our Rust crates from git.

## 6. Later, if wanted

A CI job that compares the lockfile with the advisory database (`cargo deny check advisories`), so the next unmaintained package is seen without an audit.

## 7. Phases

Done: P1 (golden tests), P2A (octocrab 0.55), P2B (the update check), P2C (ages without a chrono type), P3 (the cache, and chrono out). The release: P7 of [license-edit-show-default](license-edit-show-default.md#9-phases).
