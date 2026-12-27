# Replace chrono

Status: **done**, to be released as **3.9.0**.

## TL;DR

- **Why:** chrono is officially unmaintained (RUSTSEC-2026-0543). There is no known vulnerability. It is the only open advisory of our lockfile; after this plan there is none.
- **What:** octocrab 0.54 → 0.55, which itself moved from chrono to `jiff`, and our own few uses of chrono → `jiff`. chrono then leaves the dependency tree completely.
- **For users nothing changes:** same `--json`, text, Node.js values, cache and files; 3.8.0 and 3.9.0 read each other's files. Only exception: cached builds dated outside the years 0 to 9999 (R3), which takes a broken clock or file system.
- **For Rust callers** some public types change (`DateTime<Utc>` → `Timestamp`); told in the release notes.
- **How:** golden tests pin today's formats (done); four small replacements are proven against them.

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

## 3. The rules in the code

| Rule | Where |
|---|---|
| A time a user or script reads is written by `rfc3339` (`Z`) or `rfc3339_with_offset` (`+00:00`): 0, 3, 6 or 9 digits, trailing zeros kept | `storage/src/time.rs` |
| Milliseconds are rounded down, before 1970 too (`div_euclid`; jiff's `as_millisecond` rounds towards zero) | `to_ms` in `storage/src/db/mod.rs` |
| A stored time outside `Timestamp`'s range is corrupt metadata: `stored timestamp <ms>ms is out of range`, never jiff's own text | `from_ms`, same file |
| `repair` takes the time of a build directory, or "now" if it is outside the range | `build_time` in `storage/src/maintenance.rs` |
| An age may reach back to `EARLIEST_MS` (-262143-01-01T00:00:00Z, chrono's first instant); a cutoff before `Timestamp::MIN` becomes that | `cutoff` in `core/src/maintenance.rs` |

## 4. Risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | A format changes unseen: today's samples replace times by `<TIME>`, the other tests use whole seconds only | P1 pins exact texts, with trailing zeros, before anything else changes. Its tests name no chrono type, so P2B–P3 pass them **unchanged** |
| R2 | octocrab 0.55 behaves differently | It compiles and passes the fake-GitHub tests without a change (§1). P2A comes early, alone, with real calls (§7) |
| R3 | **Stored times outside jiff's range** (before -9999-01-02 or after 9999-12-30) are no longer readable: a build with one is never a hit and cannot be cached again, `cache info` fails with `corrupt stored metadata`. Years below 0 print with six digits (`-000001-…` instead of `-0001-…`) | Accepted: only a broken clock or file system writes such times (`repair` takes a build directory's time). As today for times outside chrono's range, `cache repair` finds the record and rebuilds the index: it re-indexes **builds only**, cached releases are downloaded again when needed. `cache clear` works too. From P3 on `repair` stores no such time, and no longer panics on one beyond year 262142. Accepted too: a system clock past 9999-12-30T22:00Z makes `cache clean` and `cache repair` panic (jiff's "now"), and leaves a build uncached |
| R4 | Rust callers must change code | Release notes text (§6, P3). The compiler finds every place |
| R5 | A later change prints a `Timestamp` directly | D3 in the docs of `time.rs`; the golden tests |
| R6 | octocrab 0.55.6 and jiff 1.1.1 are weeks old | Exact versions in `Cargo.lock`. Take a newer patch release only if its changelog is read |
| R7 | Collision with the parallel plan (`apvm license edit/show`, default license) | It touches `cli/src/commands/license`, `core/src/license`, napi's license code and the skill; this plan none of them. Shared: `Cargo.lock` and READMEs at most (other sections). `crates/napi/Cargo.toml` changes here in P3 (one line) |

## 5. Stack

Rust ≥ 1.97, edition 2024. **jiff 1.1.1**, **octocrab 0.55.6**. Everything else as in `Cargo.lock`: update only the named packages (`cargo update -p <name>`), never all.

## 6. Phases

| Phase | Depends on | Parallel with | Effort | Difficulty |
|---|---|---|---|---|
| P1 golden tests: **done** | – | – | S | easy |
| P2A octocrab: **done** | P1 | P2C | XS | easy |
| P2B update check: **done** | P2A (`Cargo.toml`, lock) | P2C | XS | easy |
| P2C ages: **done** | P1 | P2A, P2B | S | medium |
| P3 the cache: **done** | P2A–P2C | – | M | medium |

All are independent of the license plan. Every phase ends with the validation suite of AGENTS.md (`fmt`, `clippy`, `test`, `doc`), with throwaway `APVM_*` paths.

**Existing tests:** where a phase changes a type, tests that name the old type must be translated (same values, same assertions); say so in the commit message. The golden tests of P1 must not change.

### P1. Golden tests (done)

They pin today's texts and limits and name no date library, so **they must pass unchanged** after each later phase. A change to one of them means a format changed.

| File | Tests |
|---|---|
| `cli/src/commands/cache/json/tests.rs` | `info_writes_every_time_exactly_as_released_versions_do` (the table, with `Z`), `info_has_the_oldest_and_the_newest_time_each_in_its_field` |
| `napi/src/cache_types.rs` | `usage_writes_every_time_exactly_as_released_versions_do` (the table, with `+00:00`) |
| `storage/tests/integration.rs` | `a_stored_time_out_of_range_is_corrupt_metadata_that_names_the_value`, `repair_rounds_the_time_of_a_build_directory_down_to_the_millisecond` (Unix), `the_copy_of_a_corrupt_database_is_named_after_the_time_in_milliseconds` |
| `core/src/maintenance.rs` | `an_age_finds_exactly_the_builds_unused_for_longer`, `an_age_may_reach_back_to_the_earliest_instant_and_no_further` (the limit to about 38 years; `cutoff_reaches_back_to_the_earliest_instant_and_no_further` pins it exactly) |
| `cli/src/update_check.rs` | `a_state_file_is_written_back_byte_for_byte`, `every_spelling_of_an_instant_loads_as_that_instant` (`.12Z` too: 3.8.0's reader takes what 3.9.0 will write), `a_last_check_that_is_no_instant_loads_as_the_default_state`. A written `.120Z` is not pinned: D4 |

The table (`GOLDEN_TIMES` in both files):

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

### P2A. octocrab 0.55 (done)

octocrab is 0.55.6, and with it `jiff`, `jiff-core`, `jiff-static` 1.1.1 and `portable-atomic-util` 0.2.8 came into the lockfile. No code changed. chrono now comes from our own crates only.

Checked against the real GitHub, without a token, next to the released 3.8.0: a public PR and a commit resolve with the same output, and a PR that does not exist gives the same text. A release, its asset list and the download of an asset were checked through `GitHubClient`: only BackWPup supports `release:`, and its repository is private.

### P2B. The update check (done)

`update_check.rs` uses jiff, declared once for the workspace. Accepted: a file with a time jiff cannot read (§1) counts as empty, which costs one extra check. Checked on a terminal: 3.8.0 and this version read each other's `update-check.json`, show its notice and leave it as it is.

### P2C. Ages without a chrono type (done)

`parse_duration` returns `std::time::Duration`; amounts up to chrono's limit (`MAX_AGE_SECS`) parse.

### P3. The cache, and chrono out (done)

chrono is in no manifest and not in the lockfile (322 → 313 packages, none with an advisory in OSV's crates.io data of 2026-12-27; before, only chrono). The rules are in §3. The skill, `--help`, `index.d.ts` and the samples in `cli_json/` did not change.

Checked with the released 3.8.0 and this version in turn on one cache, filled by real `apvm build` runs of a small local repository that git takes for Imagify's: each serves the other's builds from the cache; `cache info`, `verify --checksum` and `clean --older-than … --dry-run` (limits and errors too) are the same byte for byte, also after this version cleaned, collected and repaired, and for all times of P1's table. After R3's case (`253402207201000`) `cache repair` works as described there.

**Text for the release notes:** *"apvm no longer uses the unmaintained library chrono (RUSTSEC-2026-0543); nothing changes in use. **Rust library users:** times in `apvm_storage` and `apvm_core::maintenance` are `Timestamp` (jiff 1.x, re-exported) instead of `chrono::DateTime<Utc>`; `parse_duration` returns `std::time::Duration`; `apvm_core::Error::GitHub` holds the error of octocrab 0.55."*

The version bump and the release are one common step with the license plan, after both.

## 7. Not verified

- octocrab 0.55.6 with a token against the real GitHub (private repositories, `release:` of BackWPup). Tests with a local fake pin that the token is sent once, and not to another host after a redirect.
- macOS and Windows: CI.
- Effect on binary size and build time.
- That nobody uses our Rust crates from git.

## 8. Later, if wanted

A CI job that compares the lockfile with the advisory database (`cargo deny check advisories`), so the next unmaintained package is seen without an audit.
