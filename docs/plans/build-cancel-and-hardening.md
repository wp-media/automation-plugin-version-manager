# Build cancel, build timeout, and two hardening fixes

Status: **implemented** (2026-12-26) for **3.6.0**, with [json-output](json-output.md) (phases "J…"); only P3, the release of both, is open. Covers [#2](https://github.com/wp-media/automation-plugin-version-manager/issues/2) and E10, E11 of [site-deployment §15](site-deployment.md#15-enhancements-after-340). This file keeps the decisions, the rules for later changes, the limits, what is missing and what was not tested. The behavior is documented once, for users: [CLI](../../crates/cli/README.md#time-limits), [napi](../../crates/napi/README.md#time-limits) and [core](../../crates/core/README.md#time-limits-and-cancelling) (what each limit covers, the steps, the guarantee of a stop). Paths are under `crates/`.

## TL;DR

- **#2 timeout:** two limits, on by default: 30 min per step, 1 h per build. Changed with `apvm build --step-timeout`/`--timeout <SECS>` and napi `stepTimeoutMs`/`timeoutMs`. Error `BuildTimedOut`, naming the step.
- **#2 cancel:** napi `signal: AbortSignal` on `build()` and `warmCache()`. Code `BuildCancelled`.
- **A stopped build leaves nothing behind** that could harm a retry or the cache (D4, §2).
- **E11:** apvm no longer panics reading a plugin's version when a multibyte character crosses byte 8192 of its main file.
- **E10:** `config.json`, which holds the GitHub token, is saved private and atomically.
- What 3.6.0 lacks: §3.

## 1. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | E11 uses `find_header_version_span` (the parser that rewrites the version) on the whole file, decoded with `from_utf8_lossy`. The rewrite itself still reads strict UTF-8. | One parser for reading and rewriting; the first `Version:` line wins, as in WordPress. A lossy rewrite would corrupt the file. |
| D2 | E10: a saved config is `0600` on Unix wherever the system allows it, also if it was `0640`, for the public `save_config` too. A read-only file is still refused. Directory modes stay. | It holds a token. `~/.apvm` is shared with `bin/` and `cache/`. |
| D3 | E10: where an atomic replace is impossible (dangling symlink, `EBUSY` of a bind-mounted file, a directory without write access, another owner's file), write in place, then set `0600`. | These setups worked before. |
| D4 | Detached cache work never touches a path the caller knows: cache-to-output copies are made in the build's own future, and the store reads from a private copy, or from the cache for reused files. | Cache work runs in `spawn_blocking`, which outlives a dropped build: a stopped build could cache the **next** build's zip under its own commit, or overwrite it. An "abandoned" flag cannot close it alone: between checking it and renaming, the caller may already have written its new zip. Price: one more copy of the zips. |
| D5 | Core gets one field, `limits: BuildLimits { build, step }`, on `BuildRequest` and `WarmRequest`. Rust callers cancel by dropping the future. | One place for the defaults; dropping already kills the processes. |
| D6 | The signal is read by our own code with `addEventListener`, and its TypeScript type is spelled out. | napi 3.17.0's own `AbortSignal` type sets `signal.onabort`, which replaces the caller's handler; the name `AbortSignal` does not compile for a caller with neither `@types/node` nor the DOM library. |
| D7 | Codes `BuildCancelled` and `BuildTimedOut` (with `err.timeoutMs`, and `err.step`: the step's name, or `null` for the build limit). `AbortSignal.timeout()` gives `BuildCancelled`. Install code: `build_timed_out`. | #2 asks to tell them apart from a failed build. |
| D8 | CLI: whole seconds, 1 to 86400. napi: whole milliseconds, 1 to 86400000. No "off" value. A step limit above the build limit is allowed. | JS convention; same as `wp run --timeout`. 24 h is as good as off. |
| D9 | A timed-out *optional* tool install only warns, like any other failure of it. | Existing rule in `ensure_tool_dependencies`. |
| D10 | By the user: 30 min per step and 1 h per build; installs get only the defaults in 3.6.0; #3 waits for 3.7.0. | The slowest build we have a number for is BackWPup pro-en, about 5 min in total (#3). |
| D11 | A delivered build waits at most 60 s for its cache write. Then the write is **given up**: cancelled if still queued, else its private copies are removed under it, so it records nothing. | A held cache lock made such a build hang forever. Sweeping old `apvm-store-*` directories instead would leave a private plugin's code there for a day or more, and do nothing on Windows. |

## 2. Rules for later changes

- **Cache:** a record is only made from bytes no other build can change, never from the output directory. No `spawn_blocking` closure in `core/src/commands/` receives that directory.
- **Workspace:** no `tokio::fs`, `spawn_blocking` or spawned task of the build pipeline writes to the workspace or a path the caller knows, nor creates anything in a temp directory: it would go on after a stop and recreate what was removed. What writes there is synchronous. `stop_tests` stops a build at every pause.
- **Steps:** a new `await` of the pipeline goes into a limited step (`deadline::within`, names in `deadline::step`); only cache lookups may be outside. `step_limit_tests` checks every pause.
- **Delivery:** `BuildCommand::produce` awaits nothing after it, or a delivered build could be reported as timed out. `delivery_tests` checks it.
- **napi:** never attach handlers to the returned promise: it would hide the caller's unhandled rejection. An abort up to the completion callback wins over any outcome (`sites::settled`).
- **Tests with time:** `start_paused` only where everything pending is a tokio timer: with a child process pending, the paused clock jumps ahead and a 30 min limit "expires" at once. Else use `apvm_process::test_support` (`jump`, `during`, `must_end`; rules in its docs). The runtime must end before the temp directory is removed.

## 3. Not in 3.6.0

| Missing | Effect | Suggested |
|---|---|---|
| Cancel and custom limits for `installBuild()` and `apvm wp install` | Default limits only; workarounds in the READMEs | Later: needs a rule for a site that is already changing |
| Killing background processes whose parent exited, on any system | They survive a stop; one that holds a step's output pipe also keeps the step waiting, up to its limit | Process groups or cgroups, own plan |
| Killing the whole tree on Windows | `npm`/`composer` under `cmd` may go on, and keep the workspace directory in place | Job Objects, own plan |
| CLI Ctrl+C cleanup | A process that ends during a build, or in the up to 60 s of its cache write (Ctrl+C, `SIGKILL`, a Node service that exits), leaves a temp directory behind (workspace, or the copies for the cache) | Small follow-up |
| Interrupting synchronous work (delivery, zip creation, builder hooks) | A stop is noticed only once it returns | No plan |
| A limit in the sync `Apvm::new` and `Apvm::new_empty` with no cache yet and its lock held | They wait (documented) | Use `Apvm::new_async` |
| `signal`/`timeoutMs` on `buildFrom*` and `downloadRelease` | Use `build()` | No plan |
| A limit for opening the `--repo` clone (`build`, `wp install`) | A `git` that hangs there (e.g. a dead network mount) hangs apvm | Small follow-up |
| #3 duplicate parallel builds | Both still build in full | 3.7.0 |
| #1 WP Rocket license in the zip | None | Needs decisions on key storage |
| Protecting an old `config.json` nobody saves again | Keeps its mode | Release note |

## 4. Remaining risks

| Risk | Mitigation |
|---|---|
| A default limit stops a slow but healthy build | D10; the error says how to raise the limit; release note |
| Cache lock held for long: each build waits 60 s, and in a service one blocked thread per build stays until it is released | Warning per build |
| Private copies are made in the async code and block it for a moment | Same as delivery; a few zips |
| Killed `npm`/`composer` corrupts their global caches | Same as Ctrl+C |
| Detection can change: files with no version found before (`VERSION:`, `Version: 1.2.3 */`, `Version: 1.2.3 beta`), and files whose **first** `Version:` line was skipped before and now wins | The first line is what WordPress uses; neither WP Rocket nor Imagify has such a header; tested |
| A config shared through group permissions (`0640`) stops being readable by the group | Deliberate (D2); release note |
| New error variant and struct fields break Rust callers | Minor release, listed in the notes (as in 3.4.0 and 3.5.0) |

## 5. Not tested

- A stalled release download or version lookup, end to end: both URLs are GitHub's own (`core/src/github/client.rs`), so a test seam stands in for them.
- A panic of a call's work inside Node: no build can be made to panic from JS. A unit test covers `sites::outcome`; it was seen in the addon with a panic put in by hand.

## 6. Phases

Done: P1.1 (E11), P1.2 (E10), P1.3–P1.4 (creating the instance and leaving the CLI always end), P1.5–P1.6 (D4, D11), P2.1A–P2.1C (limits on the build, builder commands, pipeline steps), P2.2A–P2.2B (stopped builds leave nothing, defaults on), P2.3 (CLI flags), P2.4 (napi limits), P2.5A–P2.5B (napi `signal`).

### P3 — Release 3.6.0

- **Done:** version bump, E10 and E11 marked in site-deployment §15, this plan trimmed.
- **Open:** the [release steps](../../README.md#releasing), the GitHub release notes, closing #2 once released.
- **Notes must say** (plus those of [J7](json-output.md#5-phases)): the new options, codes and the guarantee of a stop; builds now have default limits, how to raise them, and the workaround for installs; the install code `build_timed_out`; new `Error::BuildTimedOut` and `limits` fields (exhaustive matches and struct literals); Rust callers need a Tokio runtime with time enabled (`enable_all`), else a build panics; `config.json` is saved `0600`; an existing one becomes private at the next `apvm config set`/`unset`, or now with `chmod 600 ~/.apvm/config.json`; on Windows only the direct child is killed.
