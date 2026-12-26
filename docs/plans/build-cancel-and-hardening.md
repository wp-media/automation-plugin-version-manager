# Build cancel, build timeout, and two hardening fixes

Status: **decided** (2026-12-24), not started. Target **3.6.0**, together with [json-output](json-output.md) (phases "J…" below). Covers [#2](https://github.com/wp-media/automation-plugin-version-manager/issues/2) and E10, E11 of [site-deployment §15](site-deployment.md#15-enhancements-after-340). Line numbers: `develop` at `d842e0b`; paths are under `crates/`. Audited 2026-12-24; every finding was reproduced or read in the code before it was applied.

## TL;DR

- **#2 timeout:** two limits, on by default: 30 min per step, 1 h per build. Changed with `apvm build --step-timeout`/`--timeout <SECS>` and napi `stepTimeoutMs`/`timeoutMs`. New error `BuildTimedOut`, naming the step.
- **#2 cancel:** napi `signal: AbortSignal` on `build()` and `warmCache()`. New error code `BuildCancelled`.
- Dropping a build's future already kills its processes (F4). But a stopped build can today leave work behind that **caches another build's zip or overwrites it** (F7). That is fixed first (P1.5, P1.6); the default limits go live only after that (P2.2B).
- **E11 (confirmed bug):** apvm panics reading a plugin's version when a multibyte character crosses byte 8192 of its main file. Fix: reuse the safe parser already in the same file.
- **E10 (confirmed):** `config.json`, which holds the GitHub token, is written in place and, with the usual umask, readable by every user of the machine. Fix: `0600` temp file, then an atomic rename.
- No new dependency. 16 small phases. What 3.6.0 will still lack: §7.

## 1. Verified facts

| # | Fact | How |
|---|---|---|
| F1 | E11: `detect_wordpress_plugin_version` slices `&content[..8192]` (`core/src/build/plugins/mod.rs:961`). `é` at bytes 8191–8192 → panic. Used by WP Rocket and Imagify; BackWPup detects no version. | ran |
| F2 | Same function: one non-UTF-8 byte anywhere is an I/O error; `VERSION:` (valid for WordPress) is not found. `find_header_version_span`, in the same file and used to *rewrite* the version, walks whole lines and ignores case. | ran; read |
| F3 | E10: `save_to_path_impl` (`core/src/config_io.rs:419`) uses `fs::write`: a new file gets `0644` under umask 022, an existing one keeps its mode; not atomic. It works through a dangling symlink, on a bind-mounted file (where a rename fails with `EBUSY`) and in a directory the user cannot write; it refuses a `0444` file. | ran each |
| F4 | Dropping a future that awaits a child kills the child and its descendants (`apvm-process`). Not killed: on Windows, anything but the direct child; everywhere, a process whose parent already exited (`sleep 4242 &` in a step survives). Such a process also keeps the step waiting while it holds its output pipe (`process::output` reads to the end). | ran; read |
| F5 | napi already cancels this way when a worker exits: `CallGuard::run` (`napi/src/teardown.rs`) races the work against a `watch` channel. | read |
| F6 | No timeout exists for builds, git, GitHub or `gh auth token`. With a stalled `gh`, creating the instance never ends; with no cache yet, it also waits for `.apvm.lock`. | ran both |
| F7 | Cache work runs in `spawn_blocking`, which outlives a dropped build. The store waits for `.apvm.lock` and only then reads the zips **from the caller's output directory**: a build stopped there, followed by another build into the same directory, cached the second zip under the first commit. A late cache-to-output copy likewise overwrites the zip of a retry. | ran both |
| F8 | Delivery, zip creation and builder hooks are synchronous: a stop is noticed only once they return. | read |
| F9 | After delivery the build still awaits the cache write and the cache's close, so a limit that passes in the last hook reports a delivered build as timed out. | ran |
| F10 | Dropping a tokio runtime waits for its blocking tasks: after a timeout, the CLI would hang as long as the cache lock is held. `Runtime::shutdown_timeout` ends in time. | ran both |
| F11 | napi-rs 3.17.0's own `AbortSignal` type sets `signal.onabort`, which replaces the caller's handler. `addEventListener` keeps it. | read; ran on Node 26 |
| F12 | An `#[napi(object)]` field can hold our own type: `Option<Either<Sig, Null>>` with `ts_type = "AbortSignal \| null"` gives `signal?: AbortSignal \| null`; a number or string there throws `InvalidArg`. | compiled, ran |
| F13 | In `build()`, a throwing getter or a wrong type throws synchronously (napi-rs reads the options before our code); every check of ours rejects. | ran |
| F14 | `sites::spawn` ends in `spawn_future_with_callback`, whose callback runs on the JS thread for both outcomes: the place to remove the listener. | read |
| F15 | With `start_paused`, tokio's clock jumps ahead while only a child process is pending: a 30 min limit "expired" after 4 ms on a 0.3 s command. `apvm-core` does not enable `test-util`. | ran |

## 2. Behavior

- **Guarantee:** when `build()`/`warmCache()` rejects with `BuildCancelled` or `BuildTimedOut`, the running step's process tree was sent `SIGKILL` (limits: F4) and its temp workspace was removed (on Windows, files still open may stay). Nothing of it writes to the output directory any more. A cache write under way finishes in the background from its own copies: a cached build is complete and right, or absent.
- **Output directory:** may hold complete zips from before the stop. Callers must ignore them.
- **Build limit:** starts when core starts the build; ends at delivery, so a delivered build is never reported as timed out. The cache write that follows has its own wait of 60 s; after that the write is given up and the build succeeds with a warning. For a **warm** the cache write is the result: it counts as a step, inside the limit.
- **Cancel:** an abort before the promise settles gives `BuildCancelled`, even if the zips were just delivered.
- **Steps** (each one's clock starts anew; the name is what the error shows):

| Step | Covers |
|---|---|
| `resolve the reference` | each of: `get_repository`, the early PR/release lookups, `ls-remote` + commits API, the release lookup of a download; local builds: open, resolve, trust, snapshot |
| `clone` | clone + fetch |
| `check out` | reset, pull, checkout (with its own fetch), overlay |
| `download the release` | all assets together |
| the builder step's label | each command: tool install, setup, build |
| `write the cache` | warm only |

- The version lookup before cloning is best-effort: at its limit it counts as "not found" and the build goes on to clone. Opening the cache and synchronous work count for the build limit only.
- **CLI:** the `[y/N]` question does not count; each attempt has its own clock.
- **What the limits cover:** everything core awaits from the call to delivery (GitHub, git, downloads, build commands, opening the cache). Not covered: synchronous work, which a limit cannot interrupt (F8); an install's own preparation (temp directory, inspecting the zips); and what a caller does before the call: with `--repo` the CLI runs `git` to open the clone before core starts (`commands/build/local.rs`), so a hang there has no limit (§7). Creating the instance also comes first, with its own waits (P1.3).
- **Installs:** `installBuild()` and `apvm wp install` build through the same code before any site changes, so they get the default limits, and only those. Someone who needs longer warms the cache first (`apvm build … --warm-cache --step-timeout …`), or, for builds that are never cached (`--repo`, `--from-repo`, untrusted forks), builds and installs with `--zip`.

## 3. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | E11 uses `find_header_version_span` on the whole file, decoded with `from_utf8_lossy`. | One parser for reading and rewriting; the first `Version:` line wins, as in WordPress. |
| D2 | E10: a saved config is always `0600` on Unix, also if it was `0640`, for the public `save_config` too. A read-only file is still refused. Directory modes stay. | It holds a token. `~/.apvm` is shared with `bin/` and `cache/`. |
| D3 | E10: where an atomic replace is impossible (dangling symlink, `EBUSY`, no write access to the directory), write in place as today, then set `0600`. | These setups work today (F3). |
| D4 | Detached cache work never touches a path the caller knows: cache-to-output copies move into the build's own future, and the store reads from a private copy, or from the cache for reused files. | An "abandoned" flag cannot close it alone: between checking it and renaming, the caller may already have written its new zip. This needs no new `apvm-storage` API (only a guard, see P1.5). Price: one more copy of the zips. Tried: F7's case then caches the right zip. |
| D5 | Core gets one field, `limits: BuildLimits { build, step }` (`Option<Duration>` each, `None` = no limit), on `BuildRequest` and `WarmRequest`. Rust callers cancel by dropping the future (documented). | One place for the defaults. |
| D6 | The signal is read by our own code with `addEventListener`. | F11. |
| D7 | Codes `BuildCancelled` and `BuildTimedOut` (with `err.timeoutMs`, and `err.step`: the step's name, or `null` for the build limit). `AbortSignal.timeout()` gives `BuildCancelled`. Install code: `build_timed_out`. | #2 asks to tell them apart from a failed build. |
| D8 | CLI: whole seconds, 1 to 86400. napi: whole milliseconds, 1 to 86400000. No "off" value. A step limit above the build limit is allowed. | JS convention; same as `wp run --timeout`. 24 h is as good as off. |
| D9 | A timed-out *optional* tool install only warns, like any other failure of it. | Existing rule in `ensure_tool_dependencies`. |
| D10 | By the user: 30 min per step and 1 h per build; installs get only the defaults in 3.6.0; #3 waits for 3.7.0. | |

## 4. Stack

Rust ≥ 1.97, edition 2024; locked: tokio 1.54.1, napi 3.17.0, napi-derive 3.8.0, tempfile 3, clap 4; Node ≥ 22.22.1. Nothing to add but tokio's `test-util` feature in `apvm-core`'s dev-dependencies.

## 5. Phases

**Every phase:** own worktree; tests in the same change; full validation suite of `CLAUDE.md`; `APVM_CACHE_DIR=… APVM_INVENTORY=…` directly on every `apvm` command. Merged to `develop` after an adversarial audit and green CI. Only edit the files listed. Never commit the generated napi files.

**Tests with time:** `start_paused` only where everything pending is a tokio timer. With a real child process or `spawn_blocking`: real clock, a limit of about 300 ms against `sleep 30` (F15).

| Phase | Goal | Size | Difficulty | Depends | Parallel with |
|---|---|---|---|---|---|
| P1.1 | E11 fix | XS | easy | none | all |
| P1.2 | E10 fix | S | medium | none | all but J1.4 |
| P1.3 | Creating the instance ends | XS | easy | none | all |
| P1.4 | The CLI exits after an error | XS | easy | J0.2 | all but J1.2A–J1.3 |
| P1.5 | Detached cache work is harmless | S | medium | none | P1.1–P1.4, P2.5A |
| P1.6 | Deliver, then cache | S | medium | P1.5 | P1.1–P1.4, P2.5A |
| P2.1A | Build limit | S | medium | P1.6 | P1.1–P1.4, P2.5A |
| P2.1B | Limit on builder commands | S | medium | P2.1A | P1.1–P1.4, P2.5A |
| P2.1C | Limit on the pipeline's steps | S | medium | P2.1B | P1.1–P1.4, P2.5A |
| P2.2A | Prove a stopped build leaves nothing | S | medium | P2.1C | P1.1–P1.4, P2.5A |
| P2.2B | Defaults on | XS | easy | P1.3, P1.4, P2.2A, J1.4 | P2.5A |
| P2.3 | CLI flags | S | easy | P2.2B, J1.2B | P2.4–P2.5B |
| P2.4 | napi `timeoutMs`, `stepTimeoutMs` | S | easy | P2.2B | P2.3, P2.5A |
| P2.5A | napi: a call can be aborted (Rust side) | S | medium | none | all but P2.4, P2.5B |
| P2.5B | napi `signal` | M | hard | P2.4, P2.5A | P2.3 |
| P3 | Release 3.6.0 | XS | easy | all, J7 | none |

J phases not named share no file with these. J3 waits for P2.3.

**Waves** (3 workers; the lanes match json-output §6; phases of a lane run one after the other):

| Wave | Lane 1 | Lane 2 | Lane 3 |
|---|---|---|---|
| 1 | J0.1 → J0.2 → **P1.4** | J1.1A → J1.1B | **P1.1 → P1.2 → P1.3 → P1.5 → P1.6** |
| 2 | J1.2A → J1.2B → J1.3 → J1.5 | J0.3 → J1.4 | **P2.1A → P2.1B → P2.1C → P2.2A** |
| 3 | J4.1 → J4.2 | J2.1 → J2.2 | **P2.2B → P2.3** → J3 |
| 4 | J4.3 → J4.4 → J4.5 | J6 → J2.3 | **P2.4 → P2.5A → P2.5B** |
| 5 | J5.1 | J5.2 | J5.3 |
| 6 | J7 → **P3** | | |

### P1.1 — Version detection never panics

- **Files:** `core/src/build/plugins/mod.rs`.
- **Do:** in `detect_wordpress_plugin_version`, `fs::read`, decode lossily, return `find_header_version_span(..)`'s value. Keep: missing file → `Ok(None)`; other read errors → the same message. Leave the rewrite function's strict UTF-8 read alone: a lossy rewrite would corrupt the file.
- **Tests:** `é` across byte 8192; a version line that starts before 8192 and ends after it; version only after 8192 → `None`; a non-UTF-8 byte; `VERSION:`; CRLF; `Version: 1.0 beta` then `Version: 2.0` → `1.0` (today `2.0`, see §6). Existing tests pass unedited.
- **Done:** no byte slicing by constant left in the function.

### P1.2 — Private, atomic config file

- **Files:** `core/src/config_io.rs`, CLI README and `SKILL.md` (one line each: the file is private).
- **Do:** split `save_to_path_impl` into `ensure_parent` and `write_private`:
  1. If the target exists and is read-only → the same "Failed to write config file" error as today.
  2. `fs::canonicalize(path)`, so a symlink stays and its target is replaced. If it fails with `NotFound` and `path` is a symlink → `write_in_place`. If `path` does not exist at all, use it as given.
  3. `tempfile` in the target's directory (`0600` on Unix), write, `sync_all`, `persist`.
  4. Creating the temp file fails with `PermissionDenied`, or `persist` fails with `ResourceBusy` → `write_in_place`.
  - `write_in_place`: open with create, truncate and mode `0600`; write; then set `0600`. If only setting the mode fails (file of another owner), log a warning and succeed. The system follows links and reports loops by itself.
- **Edge cases:** parent `""` (relative path) → use `.`; path is a directory → keep the message `Failed to write config file` (existing test).
- **Tests:** new file `0600`; `0644` and `0640` → `0600`; `0444` refused and unchanged; symlink kept, target replaced; two-hop dangling link; unwritable directory; `EBUSY` through an injected persist function (no mount needed); old content intact and no temp file left after a failure. Unix-only parts behind `cfg(unix)`; skip permission tests when running as root.
- **Done:** `apvm config set token …` leaves a `0600` file; every setup of F3 still saves.

### P1.3 — Creating the instance ends

- **Files:** `core/src/git/token.rs`, `core/src/lib.rs` (`new_with_token_resolution`, `new_async`), `napi/src/apvm.rs` (`create`), core and napi READMEs.
- **Do:** `tokio::time::timeout` of 10 s around `gh auth token`; expiry is handled like any other failure there (next source: gh's config file). Take the command and the limit as parameters of a private function, for the test. Also wait at most 10 s for the cache opened there (creating a missing cache waits for `.apvm.lock`): it is only opened early to create it, each build opens it again. napi's `create()` gets the same limit through `Apvm::new_async` (as `Apvm::new`: config token only), run in its own task so that octocrab's panic on an unusable token still rejects. The sync `Apvm::new` keeps waiting, documented.
- **Tests:** a command that sleeps gives `None` in time and is killed; a normal one still gives its token; with the lock held and no cache, both async constructors return, checked from another thread so that a hang fails; an open still queued at the limit never runs; a disabled cache needs no timer.

### P1.4 — The CLI exits after an error

- **Files:** `cli/src/main.rs`.
- **Do:** keep the runtime in a variable; after `block_on(run())`, call `shutdown_timeout(2 s)` and return the exit code. After a normal command nothing is pending, so it returns at once.
- **Tests:** a function `run_to_end(runtime, future, patience)`: with a blocking task waiting for a locked file, it returns the future's value within the patience.

### P1.5 — Detached cache work is harmless

- **Rule:** a cache record is only made from bytes no other build can change, never from the output directory.
- **Files:** `core/src/commands/{cache,build,checked_out}.rs`, `storage/src/{store,release}.rs`.
- **Built:**
  - Lookups (`spawn_blocking`) only return the stored record; the build's own future copies to the output directory, with the same fallbacks as before.
  - `FilesToStore` holds what a write reads. New files: a private copy (`apvm-store-…` temp directory, owned by the write task), taken from the workspace **before** delivery or from the downloaded bytes. Reused files: their path in the cache. A warm reads its own temp directory in place.
  - A reused file that left the cache or was resized is left out with a warning (`only partly in the artifact cache`); a failed copy gives the "could not be stored" warning.
  - Storage guard: `store` and `store_release` refuse a source that is the destination itself, so a damaged cached file is never recorded as healthy.
- **Done:** no `spawn_blocking` closure in `commands/` receives the output directory.

### P1.6 — Deliver, then cache

- **Files:** `core/src/commands/{build,cache}.rs`, `core/src/lib.rs`, `core/src/cache_status.rs`; comment in `cli/src/main.rs`, core README.
- **Built:**
  - `BuildCommand::produce` (`pub(crate)`) does everything up to delivery and returns `Produced`: the output plus `Option<StoreJob>` (P1.5's `FilesToStore`, metadata, store). Only delivering builds have a job; a warm stores inside `produce`, without a limit of its own, since its workspace must outlive the write.
  - `Produced::finish(reporter)` stores, waiting at most `CACHE_WRITE_WAIT` (60 s). `execute` = `produce` + `finish`; `Apvm::run` calls the two itself, then `close_async` (at most 10 s; also after an error from `produce`). Longest wait after delivery: 80 s (write 60, removing its copies 10, close 10), all outside P2.1A's limit.
  - A write that takes longer is **given up**: still queued, it is cancelled; else its private copies are removed under it, so nothing stays in the temp directory when the process exits, and it records nothing once it gets the lock. Warning: `this build was not written to the artifact cache within 60s; it may not be cached`. Chosen over sweeping old `apvm-store-*` directories, which would leave a private plugin's code there for a day or more and do nothing on Windows.
  - A store killed at any point leaves no record; the next one stores in full (tested by killing one).
- **Not covered:** a process that ends during those 60 s (Ctrl+C, `SIGKILL`, a Node service that exits after dropping a build) leaves the copy, as it leaves the workspace (§7).

### P2.1A — Build limit

- **Files:** `core/src/commands/{deadline,mod,build}.rs`, `core/src/{lib,error}.rs`, `core/Cargo.toml` (dev `test-util`), `napi/src/error.rs`; tests: `core/src/commands/build/delivery_tests.rs`, `core/tests/build_limit_e2e.rs`, `process/src/lib.rs` (`test_support`).
- **Built:**
  - `commands::deadline`: `BuildLimits` (D5; `None`/`None` until P2.2B; `check()` refuses zero with `Error::Config`) and `within(limit, step: Option<&str>, work: impl Future<Output = Result<T>>) -> Result<T>`. At the limit it drops `work`, then returns `Error::BuildTimedOut { limit, step: Option<String> }`; work that is done wins, however late.
  - Field `limits` and setter `.limits(..)` on `BuildRequest` and `WarmRequest`.
  - `Apvm::run` = `check()`, `within(limits.build, None, Apvm::produce)` (opens the cache, then `BuildCommand::produce`), then `finish` and `close_async`, outside the limit. The public `BuildCommand::execute` applies the limit too.
  - napi: `err.code` is `BuildTimedOut` (its properties: P2.4).
- **Rule:** `BuildCommand::produce` awaits nothing after delivery; `delivery_tests` checks it at every pause.
- **For later tests:** `test_support::jump(duration)` moves tokio's clock past a limit while a real process runs, so no test depends on the machine's speed (instead of F15's short real limits). Copy its rules too: every wait ends when the build ends (`during`); hang guards use wall-clock time on another thread, since tokio's timeouts follow the moved clock (`must_end`); the runtime ends before the temp directory is removed; `test_support::assert_all_gone` is async: tokio reaps a killed child only when its driver wakes up.

### P2.1B — Limit on builder commands

- **Files:** `core/src/build/runner.rs`, `core/src/commands/{checked_out,build,local_build,deadline}.rs`, `core/src/{deploy,error}.rs`, core README; tests: also `core/src/deploy/tests.rs`, `core/tests/build_limit_e2e.rs`, `process/{Cargo.toml,src/lib.rs}`.
- **Built:**
  - `BuildRunner::step_limit(Option<Duration>)`: each setup, build and tool-install command has all of it, and the error names the step's label. Public `run` has no limit. `CheckedOut::step_limit` carries `limits.step` to it.
  - An optional tool stopped at the limit warns `Failed to install optional tool '<name>': it did not finish within 30 min` (D9), not "The build was stopped".
  - `deploy::error_code`: `BUILD_TIMED_OUT = "build_timed_out"`.
  - `within` boxes its work, so nested limits do not grow the build's future (`Apvm::build`: 10.8 KB before, 3.5 KB now).
- **For later tests:** the clock tools are in `apvm_process::test_support`: `jump`, `during`, `lines_written`, `must_end`, `runtime`.

### P2.1C — Limit on the pipeline's steps

- **Files:** `core/src/commands/{build,local_build,deadline}.rs`, `core/README.md`; tests: `core/src/commands/build/{step_limit,delivery,from_repo}_tests.rs`, `core/tests/build_limit_e2e.rs`.
- **Built:**
  - Every call of §2's table is in `within(limits.step, Some(step::…), ..)`; the names are the constants of `commands::deadline::step`. The lookup before the clone maps its expiry to "not found".
  - `receive_assets` takes the running downloads of a release, so it is what the limit drops. `download_release` reads its options from the `BuildRequest`.
- **Rule:** a new `await` of the pipeline goes into a limited step. `step_limit_tests` checks every pause of each kind of build (`deadline::armed`); only the cache lookups may be outside, which count for the build limit.
- **Not tested end to end:** a stalled download or version lookup. Both URLs are GitHub's own (`github/client.rs`), so a test seam stands in for them.

### P2.2A — A stopped build leaves nothing behind

- **Files:** `core/src/git/{scratch,workspace,remote}.rs`, `core/src/git/local/overlay.rs`, `core/src/git/local/overlay/tracked.rs`; a test seam in `core/src/commands/build.rs`; tests: `core/src/commands/build/{stop,delivery}_tests.rs`, `core/src/deploy/tests.rs`.
- **Leaks found and fixed:**
  - Uncommitted changes: `tokio::fs::create_dir_all` runs on a thread that outlives the build and recreated the removed workspace. What writes to the workspace or to a temp directory is now synchronous.
  - A killed process still ends its system call: a file it creates while the workspace is removed makes the removal fail (9 of 2100 stops with four busy writers; none of 7000 after the fix). `ScratchDir` tries again for up to 1 s, only on "directory not empty".
- **Rule:** no `tokio::fs`, `spawn_blocking` or spawned task of the build pipeline writes to the workspace or a path the caller knows, nor creates anything in a temp directory. Those left only read, write to the cache (P1.5) or remove its private copies (`withdraw_copies`). Outside the pipeline, an install makes its private directory on a blocking thread (`private_dir_off_thread`); one that comes too late is dropped, which removes it.
- **Tests** (`stop_tests`): stopped in the clone, a setup step, a build step, a release download and a blocked cache write (build and warm); and at every pause of a local build with uncommitted changes, a registry build and a warm, blocking work still queued then running only after the stop. Each test runs in a process of its own with a private temp directory, so any leftover is found, under any name.

### P2.2B — Defaults on

- **Files:** `core/src/commands/deadline.rs`, `core/README.md`, CLI README, `SKILL.md`, `references/sites.md`.
- **Also:** napi README; tests in `core/tests/build_limit_e2e.rs`, `core/src/deploy/tests.rs`, `napi/src/apvm.rs`.
- **Built:** `BuildLimits::default()` = `DEFAULT_STEP` (30 min), `DEFAULT_BUILD` (1 h). Every way to start a build makes its request with `BuildRequest::new` or `WarmRequest::new` (an install: `deploy::build_request`, anew for each attempt), so each has them. §2's workaround needs P2.3's options, so its docs are there.
- **Tests:** with the clock moved: `build` (registry and local), `warm_cache`, `build_from_branch`, `build_package` (registry and local) are stopped in their step after 30 min, a build of three slow steps after 1 h; `install_build` too, with `build_timed_out` and the site as it was.
- **Done:** no build waits forever for anything §2 lists as covered, installs included.

### P2.3 — CLI `apvm build --timeout` and `--step-timeout`

- **Files:** `cli/src/commands/build.rs`, `cli/src/commands/build/approval.rs`, a test in `cli/tests/cli_commands.rs`, CLI README, `SKILL.md`, `CLAUDE.md` flag list.
- **Also:** what to do in an install and in napi: `cli/src/commands/wp/lifecycle.rs`, `lifecycle/text.rs`, `napi/src/{error,apvm,sites_install_build}.rs`, napi README, `references/{sites,json}.md`.
- **Built:**
  - Both options on `BuildArgs`, **not** on `SourceArgs`/`OriginArgs`, which `wp install` shares; `BuildArgs::limits` gives them to the `Job`, and `build_request` and `warm_request` take them from there. Help shows the defaults.
  - `BuildFailure`'s `Display` adds ` (raise it with --step-timeout <SECS>)` or `--timeout <SECS>` to a `BuildTimedOut`, but not at the maximum. `approval::limit_option` gives the option alone; J3 needs it, as `Failure` shows the core error without it.
  - A stopped install prints §2's two workarounds as `advice: …` lines (`text::failure_advice`), with `--json` also as `hint` notices.
  - napi has no option until P2.4, so its messages name the CLI's command (`error::longer_build`).
- **Tests:** the values; refused by `wp install`; both request types; full limits after an approval; the texts. The process test puts a `git` that hangs on `clone` first in `PATH` (about 1 s; with `.apvm.lock` held instead, creating the instance first waits 10 s for the same lock, P1.3).

### P2.4 — napi `timeoutMs` and `stepTimeoutMs`

- **Files:** `napi/src/{types,apvm,error}.rs`, napi README, `__tests__/apvm.test.ts`.
- **Do:** `timeoutMs?` and `stepTimeoutMs?: number | null` (`null`: the default) on `BuildOptions` and `WarmOptions`, read as `f64` and checked in `build_request`/`warm_request` (finite, whole, in range), since an integer type would silently wrap. Out of range → rejects with `InvalidArg`; a wrong type throws synchronously, as for every option (F13). `err.timeoutMs` and `err.step` through `core_error_props`; the message names the option to raise, for `build()`/`warmCache()` only: replace P2.3's advice to use the CLI (`error::longer_build`) there; for `installBuild()`, whose limits stay fixed, `warmCache()` with a longer limit becomes the first advice.
- **Must change:** the six `BuildOptions` literals of `buildFrom*` (`apvm.rs:647`–`958`; they use the defaults) and the test helpers `build_options`, `warm_options` (`apvm.rs:1153`, `1170`).
- **Tests:** `NaN`, `0`, `-1`, `1.5`, too large, `null`; expiry gives `BuildTimedOut`, `err.timeoutMs` and `err.step`.

### P2.5A — A call can be aborted (Rust side)

- **Files:** `napi/src/{teardown,sites}.rs`, `napi/Cargo.toml` (dev-dependency `apvm-process`).
- **Built:** `CallGuard::run_until(abort: Option<watch::Receiver<bool>>, work)`; `run` = `run_until(None, ..)`. Order: teardown, abort, work; an abort during the poll that finishes the work still wins. A sender dropped at `false` never aborts, one dropped at `true` does. `Cancelled::Aborted` becomes a `Rejection` with code `BuildCancelled`. An abort leaves the env's `ProcessScope` open: only the aborted call's processes are killed.

### P2.5B — napi `signal`

- **Files:** a new `napi/src/abort.rs`, `napi/src/{lib,types,apvm,sites}.rs`, napi README, a new `__tests__/abort.test.ts`.
- **Do:**
  - Field `signal` as in F12. `from_napi_value` only keeps the raw value: no property reads, no listener.
  - In `build()`/`warmCache()`, **after** every other option was validated: check for a boolean `aborted` and the functions `addEventListener`/`removeEventListener`, else reject with `InvalidArg`. Then a small script (like `EXIT_HOOK_INSTALLER`) adds a `{ once: true }` listener that flips the channel and returns a `remove` function, kept as a `FunctionRef`.
  - `spawn` gets a variant taking the receiver and `remove`, and calls `remove` in its completion callback (F14). That callback must check the receiver again and reject with `Cancelled::Aborted`: the work may have finished while its result was still queued for the JS thread (§2, Cancel). Keep a clone of the receiver for it.
  - The same variant turns a panic of the work into a `Rejection` (e.g. `catch_unwind` around each poll). Otherwise napi 3.17.0 rejects from its own watcher task and drops the completion callback uncalled (`execute_erased_future`), so the listener would stay.
- **Edge cases:** already aborted (the event never fires again) → reject, starting no process; one signal shared by many builds → each stops, none leaves a listener; abort after settling → no effect; a throwing `aborted` getter → rejected through `settle_read`; if the promise cannot be created, remove the listener; never attach handlers to the returned promise (it would hide the caller's unhandled rejection); right after the rejection a killed process may still be listed for some milliseconds, so tests must poll.
- **Tests:** the edge cases (`events.getEventListeners`); work that panics still rejects and runs the callback; the caller's `onabort` still runs; processes gone after the rejection (`__tests__/processes.ts`, Unix); `AbortSignal.timeout()`; the Node process exits while a signal is still referenced; a type test for `AbortSignal | null`.

### P3 — Release 3.6.0

- Version bump and release steps as for 3.5.0 ([build-sources P4](build-sources.md#p4--release-350--xs--easy--depends-p11p37)). Mark E10 and E11 done in site-deployment §15. Trim this plan. Close #2 once released.
- **Notes must say** (plus those of J7): the new options, codes and §2's guarantee; builds now have default limits, how to raise them, and the workaround for installs; the install code `build_timed_out`; new `Error::BuildTimedOut` and `limits` fields (exhaustive matches and struct literals); Rust callers need a Tokio runtime with time enabled (`enable_all`), else a build panics; `config.json` is always saved `0600`; an existing one becomes private at the next `apvm config set`/`unset`, or now with `chmod 600 ~/.apvm/config.json`; on Windows only the direct child is killed.

## 6. Risks

| Risk | Mitigation |
|---|---|
| A default limit stops a slow but healthy build | The slowest build we have a number for is BackWPup pro-en, about 5 min in total (#3); the error says how to raise the limit; release note |
| A stop breaks the cache or a retry | P1.5 and P1.6 before any limit; P2.2A before the defaults |
| Copies in the async code block it for a moment | Same as today's delivery (F8); a few zips |
| Cache lock held for long: each build waits 60 s, and in a service one blocked thread per build stays until it is released | Warning per build; today such a build hangs forever |
| Listener leak in a long-running service | Removed on every outcome; tested with one shared signal |
| Killed `npm`/`composer` corrupts their global caches | Same as Ctrl+C today; documented |
| Detection can change: files with no version found before (`VERSION:`, `Version: 1.2.3 */`, `Version: 1.2.3 beta`), and files whose **first** `Version:` line was skipped before and now wins | The first line is what WordPress uses; neither WP Rocket nor Imagify has such a header; tested |
| A config shared through group permissions (`0640`) stops being readable by the group | Deliberate (D2); release note |
| New error variant and struct fields break Rust callers | Minor release, listed in the notes (as in 3.4.0 and 3.5.0) |

## 7. Not in 3.6.0

| Missing | Effect | Suggested |
|---|---|---|
| Cancel and custom limits for `installBuild()` and `apvm wp install` | Default limits only (§2) | Later: needs a rule for a site that is already changing |
| Killing background processes whose parent exited, on any system | They survive a stop (F4) | Process groups or cgroups, own plan |
| Killing the whole tree on Windows | `npm`/`composer` under `cmd` may go on, and keep the workspace directory in place | Job Objects, own plan |
| CLI Ctrl+C cleanup | Interrupted builds leave a temp directory behind (workspace, or the copies for the cache) | Small follow-up |
| A limit in the sync `Apvm::new` and `Apvm::new_empty` with no cache yet and its lock held | They wait, as today (documented) | Use `Apvm::new_async` |
| `signal`/`timeoutMs` on `buildFrom*` and `downloadRelease` | Use `build()` | No plan |
| A limit for opening the `--repo` clone (`build`, `wp install`) | A `git` that hangs there (e.g. a dead network mount) hangs apvm, as today | Small follow-up |
| #3 duplicate parallel builds | Both still build in full | 3.7.0 |
| #1 WP Rocket license in the zip | None | Needs decisions on key storage |
| Protecting an old `config.json` nobody saves again | Keeps its mode | Release note |
