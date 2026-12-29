# APVM NAPI — Node.js Bindings

Node.js bindings for the **Automation Plugin Version Manager**, powered by [`napi-rs`](https://napi.rs/) 3. Exposes the [`apvm-core`](../core/README.md) library as a native addon with full async/Promise support on the [Tokio](https://docs.rs/tokio/1) runtime.

All build operations return JavaScript Promises and run on the Tokio runtime without blocking the Node.js event loop. Progress events are delivered via a thread-safe callback using [`ThreadsafeFunction`](https://docs.rs/napi/3/napi/threadsafe_function/struct.ThreadsafeFunction.html). The callback is best-effort: an exception it throws, or a rejection of a promise it returns (an `async` callback), is discarded, so it never fails the call or crashes the process. Discarded errors do not reach `process.on('uncaughtException')` or `'unhandledRejection'`, so handle errors inside the callback if you need to see them. Methods are safe to call from worker threads: a worker may exit while its calls are still pending without affecting the rest of the process.

When the thread that made a call goes away first, the processes the call started are killed. A worker that exits or is terminated cancels its pending `Apvm` calls (every `Apvm` method that returns a promise): every process they started — git and its helpers, build steps and the tools these run — is killed with its whole process tree, and their async work is dropped (a file or cache write already under way on a blocking thread finishes first). The worker's teardown waits for that, at most 2 s. A worker exiting stops only its own calls, never another thread's. When the main thread ends the process — `process.exit()`, an uncaught exception or unhandled rejection, or its event loop emptying while a worker still runs — the processes of every thread's calls are killed too; for this, the first call on each thread adds one `exit` listener to its `process` (it ignores a `process.emit('exit')` that is no real exit). On Windows, only each call's own child process is killed, not the processes that child started. `ApvmCache` methods start no processes and run to completion. Not covered: a process that leaves its tree by outliving its own parent (e.g. a daemon a tool starts), and a Node.js process killed by a signal it does not handle (e.g. `SIGTERM`, `SIGKILL`), which runs no cleanup, so processes it started may outlive it. A [container](#builds-in-a-container) of a build ends in all these cases, also on Windows.

## Requirements

- **Runtime**: Node.js ≥ 22.22.1 (the package's `engines`; the addon uses [N-API 8](https://nodejs.org/api/n-api.html))
- **Build from source** (only if no prebuilt binary for your platform): the same Node.js + Rust toolchain
- **Sites** (`SiteInventory` needs nothing; `SiteManager` and `installBuild` do): the OpenSSH client and servers set up as the CLI's ([setup](../../.claude/skills/apvm-cli/references/sites.md#setup--requirements-sudo-wordpress-user): requirements, sudoers recipes, the WordPress user, multisite, OPcache)

## Prebuilt Binaries

Prebuilt `.node` binaries are shipped for these platforms and loaded automatically:

| Binary                           | Platform                   |
|----------------------------------|----------------------------|
| `apvm-napi.darwin-arm64.node`    | macOS (Apple Silicon)      |
| `apvm-napi.darwin-x64.node`     | macOS (Intel x64)          |
| `apvm-napi.linux-x64-gnu.node`  | Linux x86_64 (GNU/glibc)  |
| `apvm-napi.linux-arm64-gnu.node`| Linux arm64 (GNU/glibc)   |
| `apvm-napi.win32-x64-msvc.node` | Windows x64 (MSVC)        |

If your platform is not listed, the package install attempts to compile the addon locally. Building from source requires:

- Node.js ≥ 22.22.1
- Rust toolchain (`rustup`, `cargo`, `rustc`) on `PATH`
- C compiler and linker. On Debian/Ubuntu: `build-essential`, `pkg-config`, `libssl-dev`

```sh
# Build locally (release)
npm i
npm run build
```

## Quick Start

```ts
import { Apvm } from 'apvm-napi';

// Create an instance with automatic GitHub token resolution.
// Tries: config → GITHUB_TOKEN env → GH_TOKEN env → gh CLI → gh config file.
// A token is required for private repos (e.g., BackWPup) and recommended
// for public repos to get higher API rate limits (5,000 vs 60 req/hour).
const apvm = await Apvm.createWithTokenResolution();

// Build WP Rocket from the 'develop' branch.
// The gitRef field accepts any format: PR number, branch, tag, commit SHA,
// release tag, or special keywords like 'tag:latest-stable'.
// outputDir is where the built .zip artifacts will be placed.
const output = await apvm.build({
  project: 'wp-rocket',
  gitRef: 'develop',
  outputDir: '/tmp/output',
});

// Human-readable summary of what was built (e.g., "branch 'develop' @ a1b2c3d")
console.log(output.description);

// The detected or provided version string (e.g., "3.17.4")
console.log(output.result.version);

// Short commit SHA (7 chars) of the exact commit that was built
console.log(output.commitShort);

// List the filename of each produced artifact (e.g., ["wp-rocket-3.17.4.zip"])
console.log(output.result.artifacts.map((a) => a.filename));
```

## API Reference

### `Apvm` Class

The main entry point. Created via async factory methods.

#### `Apvm.create(config?): Promise<Apvm>`

Creates an instance using the provided config. If `githubToken` is set, it is used directly.

```ts
// Minimal — default cache dir (~/.apvm/cache), no token
const apvm = await Apvm.create();

// With explicit config
const apvm = await Apvm.create({
  githubToken: 'ghp_xxxxxxxxxxxx',
});

// Build in a container by default
const apvm = await Apvm.create({ container: true });
```

> **Why is `create()` async?** The underlying HTTP client ([octocrab](https://docs.rs/octocrab/0.55)) requires a [Tokio](https://docs.rs/tokio/1) runtime during initialization.

Both factory methods wait at most 10 s for a missing cache that another process has locked; the first build then creates it.

#### `Apvm.createWithTokenResolution(config?): Promise<Apvm>`

Creates an instance with automatic GitHub token resolution. Tries these sources in order:

1. `githubToken` field in the config (if provided)
2. `GITHUB_TOKEN` environment variable
3. `GH_TOKEN` environment variable
4. `gh auth token` command ([gh CLI](https://cli.github.com/) ≥ 2.17.0), killed and skipped after 10 s
5. gh CLI config file (`~/.config/gh/hosts.yml`)

```ts
const apvm = await Apvm.createWithTokenResolution();
console.log('Has token:', apvm.hasToken());       // true/false
console.log('Source:', apvm.tokenSource());        // e.g., "GITHUB_TOKEN env"
```

### Instance Methods

#### `apvm.hasToken(): boolean`

Returns `true` if a GitHub token is available. Required for private repos (e.g., BackWPup).

#### `apvm.tokenSource(): string | null`

Returns where the token came from: `"config file"` (the `githubToken` option; apvm's own config file is never read here), `"GITHUB_TOKEN env"`, `"GH_TOKEN env"`, `"gh auth token"`, or `"gh config file"`. Returns `null` if no token.

#### `apvm.listProjects(): string[]`

Returns registered project names (e.g., `["backwpup", "wp-rocket"]`).

### Build Methods

#### `apvm.build(options, onProgress?): Promise<JsBuildOutput>`

The primary build method. Accepts a flexible `gitRef` string.

**Fork PRs need approval** (unless the PR's head repository belongs to the project repository's owner, `wp-media`: exact login, case ignored; such a PR builds without approval, with credential variables, and is cached like a same-repo PR, though still pinned to its resolved head; a deleted head repository is not trusted). Building one runs that fork's npm/composer scripts on this machine with your permissions, so `build()` rejects it (before the cache, before anything is cloned or run, even when cached) unless the options approve it: `approvedForkCommit: '<full sha>'` (that commit only: a later push rejects with `ForkApprovalStale`) or `trustFork: true` (any commit). Both together reject with `InvalidArg`; `null` counts as absent for either. `approvedForkCommit` is passed through as given: only the full 40/64-hex head SHA (any case) matches. It is ignored for code from the project's repository. Approved fork builds run without the credential variables (GitHub, npm and Composer tokens, `SSH_AUTH_SOCK`). Nothing is remembered: every call approves again. `installBuild()` takes the same two options, and `repoPath`/`includeUncommitted`/`fromRepo` ([below](#site-manager)); `buildFromPr()` takes none (an untrusted fork PR rejects with `ForkNotApproved`: use `build()` with `gitRef: 'pr:<N>'`). An approved fork PR is built from `refs/pull/<N>/head` at exactly the approved commit (if the fetched ref doesn't contain it — a new push, or GitHub's ref lagging — it rejects with `GenericFailure`: `… doesn't contain resolved commit …`) and is never stored in the cache (a cached build of its commit is still served). So `warmCache()` of an untrusted fork PR rejects with `GenericFailure` (`… not owned by the registry owner; such builds are never cached, so there is nothing to warm …`) before the approval check, whatever its options.

| `err.code` | Properties (raw; `null` when unknown) |
|---|---|
| `ForkNotApproved` | `prNumber`, `headRepo` (`owner/repo`), `headLabel` (`owner:branch`), `commit` (the full SHA to approve) |
| `ForkApprovalStale` | `prNumber`, `approved` (as given), `current` (the PR's head SHA now) |
| `LocalRepoNotTrusted` | `repoPath` (the repository's root), `origin` (its URL, no credentials; `null` without an `origin`), `reason` (below), `commit` (the full SHA to approve) |
| `LocalApprovalStale` | `repoPath` (the repository's root), `approved` (as given), `current` (the full SHA `gitRef` resolves to now) |

```ts
const options = { project: 'wp-rocket', gitRef: 'pr:9172', outputDir: '/tmp/output' };
let output;
try {
  output = await apvm.build(options);
} catch (err) {
  if (err.code !== 'ForkNotApproved' || !err.commit) throw err;
  // Show the user err.headRepo / err.headLabel and err.commit, then, if they trust it:
  output = await apvm.build({ ...options, approvedForkCommit: err.commit });
  // A push in between rejects with err.code === 'ForkApprovalStale' (err.current): ask again.
}
```

**Local repositories.** `repoPath: '<absolute dir>'` builds `gitRef` from that local git repository instead of GitHub: the directory's work-tree root is cloned to a temp dir (your checkout is never modified), so `gitRef` is a local ref (`branch:`/`tag:`/`commit:`, or a bare tag, branch, `HEAD`, `HEAD~2`, `origin/x`, SHA; `pr:`/`release:` reject with `GenericFailure` and a hint: build a PR without `repoPath`, e.g. with `buildFromPr()`). `includeUncommitted: true` adds the staged, unstaged and untracked (not ignored) changes on top of `HEAD` (`gitRef` must resolve to `HEAD`'s commit): untracked symlinks are skipped, and so are untracked or staged files named `*-licensed-*.zip` or `.apvm-licensed-*.tmp` (any case, any folder), which hold a license key (a committed one is built as committed), and assume-unchanged/skip-worktree files are built as committed (a `warning` event each); a symlink that resolves outside the repository (committed ones too) rejects with `InvalidArg`. A local build is **never cached** (not read, not stored; `noCache` is irrelevant; `warmCache()` has no `repoPath`), and `output.local` is `{ repoPath, uncommitted }` (absent otherwise). Rejected with `InvalidArg` before anything runs: a relative `repoPath`, `includeUncommitted: true` without `repoPath`, both approvals, and an unusable path (`Local repository '<path>' …`: not a directory, not in a git work tree, a bare repository). Rejected with `InvalidArg` after the clone and checkout (`phase_*` events first) but before any build script runs: code that is not the project's (`… is not a wp-rocket repository: … missing at the built commit`); an untrusted repository reaches this check only once approved, so it rejects with `LocalRepoNotTrusted` first. Code `gitRef` can't reach on GitHub (another repository, such as a GitHub Security Advisory private fork) builds with [`fromRepo`](#other-github-repositories); code elsewhere (a non-GitHub remote) is built this way: clone it yourself and pass the clone ([recipe](../../.claude/skills/apvm-cli/references/git-refs.md#building-from-other-sources)).

The repository is untrusted, and rejects with `LocalRepoNotTrusted` (after `reference_resolved`, before anything is cloned or run), unless its code comes from a `github.com` repository of the project repository's owner (`wp-media`; any repository, any URL form). Approve it as a fork PR: `approvedForkCommit: err.commit` (that commit only) or `trustFork: true`; approved builds run without the credential variables. An `approvedForkCommit` that is not the commit `gitRef` resolves to now (e.g. `HEAD` moved after the rejection, or a prefix) rejects with `LocalApprovalStale` before the trust check, so even a now-trusted repository is not built in its place: nothing is cloned or run. `err.reason`:

| `reason` | The repository… |
|---|---|
| `noOrigin` | has no `origin` remote |
| `foreignOrigin` | has an `origin` that is not a GitHub repository of the project repository's owner (or not a URL form apvm accepts; `err.origin`) |
| `pullRequestCheckout` | has a branch at the built commit that tracks a GitHub PR ref (`gh pr checkout` of a fork PR that disallows maintainer edits, when the fork isn't already a remote, or by hand), which may come from a fork (even in a repository of the owner) |
| `foreignTracking` | has a branch at the built commit that tracks a remote other than `origin` that is not a repository of the project repository's owner (e.g. `gh pr checkout` of a fork PR that allows maintainer edits or whose fork is already a remote) |

Not detected (not a security boundary): fork code fetched by hand without tracking, merged into another branch, a detached `HEAD` at a PR commit, an older commit of a PR branch.

```ts
const options = { project: 'wp-rocket', gitRef: 'HEAD', outputDir: '/tmp/output', repoPath: '/home/me/src/wp-rocket' };
let output;
try {
  output = await apvm.build(options);
} catch (err) {
  if (err.code !== 'LocalRepoNotTrusted') throw err;
  // Show the user err.repoPath, err.reason, err.origin and err.commit, then, if they trust it:
  output = await apvm.build({ ...options, approvedForkCommit: err.commit });
  // HEAD moved in between: rejects with err.code === 'LocalApprovalStale' (err.current): ask again.
}
console.log(output.local); // { repoPath: '/home/me/src/wp-rocket', uncommitted: false }
```

```ts
const output = await apvm.build(
  {
    project: 'backwpup',
    gitRef: 'pr:123',
    version: '5.1.0',
    variants: ['free', 'pro-en'],
    outputDir: '/tmp/output',
  },
  (err, event) => {
    if (err || !event) return;
    if (event.type === 'phase_started') {
      console.log(`[${event.phase}] ${event.message}`);
    }
  },
);
```

#### The system's PHP

The build commands run with the PHP of this system, and Composer picks libraries for it: built with a newer PHP than the plugin's lowest one (`Requires PHP` of its main file), the zip may fail on sites with an older PHP. Not if its `composer.json` names the lowest one in `config.platform.php`, as BackWPup's does: Composer then picks for that. The CLI warns of it; here no event, result or error does. To compare them, read `composer --version`, which prints its PHP since Composer 2.7. A build [in a container](#builds-in-a-container) always runs with the lowest one.

#### Builds in a container

With `container: true` the plugin's build commands run in a throwaway container of Docker or Podman (4.0 or newer; Docker Desktop, OrbStack and Colima too) instead of on this system. Nothing but that engine is needed here for them: no PHP, Composer or npm.

```ts
const output = await apvm.build({
  project: 'wp-rocket', gitRef: 'pr:456', outputDir: '/tmp/output', container: true,
});
console.log(output.container); // { php: '7.4', engine: 'docker' }
```

| Where | Meaning |
|---|---|
| `container` in the options of `build()`, `warmCache()` and `installBuild()`, and in the last argument of [`buildFrom*()`](#convenience-methods) | `true`: in a container; `false`: on this system; absent or `null`: the instance's default |
| `container` in [`ApvmConfig`](#apvmconfig) | The instance's default (`false` if absent) |
| `containerEngine` in `ApvmConfig` | `'docker'` or `'podman'`: the only one to use, by `containerStatus()` and `cleanContainers()` too. Absent: the first that can be used, Docker before Podman. Only there: a call that builds or cleans refuses it (`InvalidArg`) |

The CLI's settings (`apvm config set container …`) are not read.

**When to use it.** No result, event or error recommends it, so it is said here:

- **Code of others:** an untrusted fork PR, `repoPath` or `fromRepo`.
- **This system's PHP is not the plugin's lowest** ([why it matters](#the-systems-php)): the container has the lowest PHP the plugin supports, read from `Requires PHP` in its main file at the built commit.
- **Windows, for every plugin:** builds directly on it are little tested in real use. `imagify` can only be built this way there. `wp-rocket` is packaged there in another way; in a container as on macOS and Linux. [Set up Docker Desktop](../../README.md#builds-on-windows), then `Apvm.create({ container: true })`.

**What it protects, and what not.** The scripts cannot read this machine's files, environment and keys, nor apvm's token, licenses and cache: nothing is mounted, and only the sources of the built commit go in, for `backwpup` also its three private libraries. But they **reach the internet, your network and services on this machine** (on macOS and Windows count on those that listen only on `127.0.0.1` too: sure with OrbStack and Colima, most likely with Docker Desktop and a Podman machine), can send the sources away, on a cloud server probably also reach its metadata service, and see the proxy addresses of the engine's settings, a password in them included. The zip holds what they made: it is only as trustworthy as its code, on every site that gets it. So code of others is refused as on the system until `approvedForkCommit` or `trustFork` approves it. If the engine's own settings give every container something of this machine (Podman's `volumes`, `mounts`, `devices`), such code is not built at all (`hostMounts`), but for what looks like the container's own, above all this machine's `/sys`, which names its network devices, and, on NixOS or where Podman itself runs in a container, its `/dev/pts` with the terminals opened during the build. Keep both out of these settings.

**What it costs.** The first build makes an image: about 90 MB to download, 370 MB of disk while it is made, 210 MB kept by the engine. Another PHP version adds about 40 to 65 MB. A `container_image` event tells the numbers before the download, `image: { engine, download, peak, kept }` (the last three in bytes), only of what is missing; nothing asks, so abort the [`signal`](#cancelling) to stop it. A later version of this package may make its image again; builds remove the old one by themselves once it is a day old. [`cleanContainers()`](#what-apvm-keeps-in-the-engine) removes all. A build has at most 4 GiB of memory and 2 048 processes, and no fixed limit of disk while it runs. An engine that cannot set these limits (a rootless Podman without control groups, as in a Podman machine on Windows) builds without them, after a `warning` event. The container and its volume are removed when the build ends.

- **Never on this system instead:** without a usable engine the build rejects.
- **BackWPup** needs three private libraries. apvm fetches them on this system with `githubToken`, also for a `repoPath` build, and copies them in; the token stays outside. Without a token that can read them, or without a `composer.lock` that names their archives, the build rejects with `GenericFailure` (code of others is told of in a `warning` event: it gets them too). Versions before 4.1.1 need other private libraries and cannot be built this way.
- **apvm in a container itself** starts no other one: `container: true` of a call rejects (`insideContainer`), an instance's default builds in the container that is there, with `output.container: null`.
- **Cache:** kept apart, so a build of one kind is never served for the other. A cached one needs no engine; its `output.container` is `{ php: null, engine: null }`, as the cache does not record them.
- **A release that is downloaded** is no build: all this changes nothing for it (`output.container: null`).
- **Aborts, [time limits](#time-limits) and the end of the process** end the container. Making the image and copying in and out are steps too. One that is just starting is given up without waiting; it ends by itself right after. A killed process leaves the build's folder in the temporary directory (`<plugin>-…`: the checkout, maybe the private libraries), as without a container.
- **`installBuild()`:** only the build runs in the container, not the connections to the sites. What rules it out without an engine rejects before any site is contacted; the engine is looked for after the plan, and no site has changed when that rejects.

Errors have `err.reason` and `err.engine` (`'docker'`, `'podman'`, or `null` when none was asked); the type is `JsContainerError`. Later versions may add reasons: treat one you do not know by its `code`. A build command that fails rejects with `GenericFailure`, as on the system.

| `err.code` | `err.reason` |
|---|---|
| `ContainerUnavailable` | `insideContainer`; `noEngine` (none installed, or not the chosen one); `notRunning` (it does not answer); `noPermission` (this user may not use Docker); `notDocker` (`docker` works with another engine); `tooOld` (Podman before 4.0) |
| `ContainerFailed` | `notSupported` (the plugin has no container build); `phpUnknown` (it needs a newer PHP than this version has); `image` (it could not be made: download limit, network, …); `start`; `hostMounts` (above); `diskFull`; `died` (the container ended, or a step was killed, most likely for memory); `cutOff` (a relay or proxy ended the connection to the engine before a step ended; nothing is delivered or cached); `badResult` (no usable zip) |

#### What apvm keeps in the engine

```ts
const { engine, problem, images, bytes } = await apvm.containerStatus();
console.log(problem ? problem.message : `${engine}: ${images.length} images, ${bytes} bytes`);

const preview = await apvm.cleanContainers({ dryRun: true }); // removes nothing
const { bytesFreed, kept } = await apvm.cleanContainers();
for (const { name, message } of kept) console.log(`${name} stays: ${message}`);
```

| Method | CLI | Resolves with |
|---|---|---|
| `apvm.containerStatus()` | `apvm container status` | `JsContainerStatus`: `{ inside, engine, context, address, remote, otherEngine, otherProblem, problem, images, leftoverContainers, leftoverVolumes, bytes }`. Changes nothing |
| `apvm.cleanContainers(options?)` | `apvm container clean [--dry-run]` | `JsContainerCleanReport`: `{ dryRun, engine, context, address, remote, otherEngine, otherProblem, imagesRemoved, containersRemoved, volumesRemoved, bytesFreed, kept }`. Removes apvm's images, also those of other versions, and its leftover containers and volumes; the next build makes its image again. No prompt: the call is the consent |

Both look into the engine that the instance's builds would use, whatever its `container`; `otherEngine` is installed too, and left alone; `otherProblem: { reason, message }` says why it cannot be used, or is `null` if it was not asked (only Docker is, when Podman is used and there is no `containerEngine`). Sizes are in bytes.

- **Without a usable engine** a status resolves: `problem: { reason, message }` has the reasons of `ContainerUnavailable`, `engine` is the one it is about (or `null`), `inside` tells that apvm runs in a container itself. `cleanContainers()` rejects with `ContainerUnavailable`; if the engine stopped answering midway, the message says that something may be gone already.
- **`images`** (and `imagesRemoved`): `{ tag, kind, php, bytes, created, current, shared }`. `kind` is `'base'`, `'php'`, or, left over, `'nameless'` or `'download'`; `current: false` is of another apvm version, or `nameless`. `bytes` is without the image it stands on, so they add up. `shared: true`: an image of your own has all of it too, so removing it frees nothing, and `bytesFreed` leaves it out.
- **`kept`**, what stays of apvm's: `{ kind: 'image' | 'container' | 'volume', name, reason, message }`. `reason` is `running` or `starting` (containers), `in_use` (by any container), `needed` (an image on it stays), `making` (an image is being made), `young` (under 10 minutes old, an image may just be being made with it) or `refused` (by the engine; `message` has its words, if known; the only one for a volume). The call resolves all the same. Later versions may add reasons.
- **Options are read strictly:** an unknown key (`dryrun`), a `dryRun` that is no boolean (`undefined` and `null` too), or anything but a plain object rejects with `InvalidArg`, and nothing is asked or removed. `undefined` or `null` as the whole argument means no options: it removes.
- **Time:** seconds; with an engine that hangs, at most a minute for a status and about 5 for a clean-up. Neither can be cancelled. When the process or worker ends during a clean-up, some of it may be gone.

#### Time limits

Every build (`build()`, `warmCache()`, `buildFrom*()`, the release downloads, `installBuild()`) has two limits. `build()`, `warmCache()` and `installBuild()` have options for them:

| Option (`installBuild()`) | Limits | Default |
|---|---|---|
| `timeoutMs` (`buildTimeoutMs`) | the whole build | 3600000 (1 h) |
| `stepTimeoutMs` (`buildStepTimeoutMs`) | each step: a GitHub lookup, the clone, the checkout, each tool install or build command, the downloads of a release; in a container also fetching the private libraries, making the image, and copying in and out; for a warm, also the cache write | 1800000 (30 min) |

Both take whole **milliseconds** from 1 to 86400000 (24 h; there is no "off"), `null` is the default; any other number rejects with `InvalidArg`; another type throws synchronously from `build()` and `warmCache()`, and rejects with `InvalidArg` from `installBuild()`. The CLI's options take **seconds**. `timeoutMs` also ends a step that still has time: raise both for a step that needs longer than an hour.

A build that reaches a limit rejects with `err.code` `BuildTimedOut`, `err.timeoutMs` (the limit) and `err.step` (the step's name, or `null` for the limit of the whole build); the message names the option to raise. By then its processes were killed (on Windows only the running command itself) and its temporary workspace removed. Ignore zips already in `outputDir`. An optional tool that is not installed in time is only a `warning` event.

`installBuild()`'s two options limit its build only, not the plan or the work on the sites: no site has changed when it rejects with `BuildTimedOut` (`err.timeoutMs` and `err.step` as above).

Time spent [waiting for another build](#identical-builds) counts for `timeoutMs` (`buildTimeoutMs`).

Not limited: synchronous work (zipping, copying), and the cache write after a `build()` delivered, which has its own wait (60 s).

```ts
// 3 h in all, 2 h for one step.
await apvm.build({ project: 'backwpup', gitRef: 'pr:123', outputDir: '/tmp/output', timeoutMs: 3 * 3_600_000, stepTimeoutMs: 2 * 3_600_000 });
```

#### Identical builds

Calls for the same artifacts at the same time (project, version, commit and variants), on one instance, on several or in other processes, share one build: the others wait, then deliver the same files from the cache (`origin: 'cache'`). A call that waits gets `phase_started` with `phase: 'WaitForBuild'` and the message `Waiting for another build of …`, and `phase_completed` when the wait ends. If that build fails or is cancelled, a call that waits takes over: it never gets another call's error. The wait counts for `timeoutMs` and takes at most a quarter of it, or `stepTimeoutMs` if shorter (15 min by default); then the call gets a `warning` event and builds in the time left. So a build that needs more than three quarters of its limit can time out after a full wait: raise `timeoutMs`, or use `noCache`. For `installBuild()` the two are `buildTimeoutMs` and `buildStepTimeoutMs`. It does not wait when there is a variant left that nobody builds.

This holds for `build()`, `warmCache()`, `buildFrom*()` and `installBuild()` (which waits before any site is locked), but not with `noCache`, nor for builds that are never cached (`repoPath`, `fromRepo`, another owner's fork, caching off) and release downloads. A cache shared by several users is not deduplicated between them, and on a network drive it may not be: such builds run side by side.

#### Cancelling

`build()` and `warmCache()` take `signal`, an [`AbortSignal`](https://nodejs.org/api/globals.html#class-abortsignal) (`null` is absent). When it aborts, the promise rejects with `err.code` `BuildCancelled`. By then the build's processes were killed and its temporary workspace removed, as at a time limit; a killed process may still be listed for some milliseconds.

- Any abort before the promise settles cancels, even once the zips were delivered: ignore those in `outputDir`. A later abort changes nothing.
- A signal that already aborted rejects without starting anything. An invalid other option is reported first.
- One signal can cancel many calls. Each adds a listener and removes it when it settles; `signal.onabort` stays yours. A listener of yours that calls `stopImmediatePropagation()` hides the abort from the calls made after it.
- `signal.reason` is not used. `AbortSignal.timeout()` also gives `BuildCancelled`; only the [time limits](#time-limits) give `BuildTimedOut`.
- An object that is not an `AbortSignal` rejects with `InvalidArg`; another type throws synchronously.
- A cache write under way ends on its own: a cached build is complete, or absent.

`installBuild()`, `buildFrom*()` and the release downloads cannot be cancelled (for the last two, use `build()`).

```ts
const controller = new AbortController();
process.once('SIGINT', () => controller.abort());
try {
  await apvm.build({ project: 'wp-rocket', gitRef: 'pr:456', outputDir: '/tmp/output', signal: controller.signal });
} catch (err) {
  if (err.code !== 'BuildCancelled') throw err;
}
```

#### Other GitHub repositories

`fromRepo: 'OWNER/REPO'` builds the project from another github.com repository instead of its own: mainly a GitHub Security Advisory temporary private fork, whose PRs the project's repository can't reach. Only the name is accepted (`OWNER` 1–39 letters, digits or `-`, not starting with `-`; `REPO` 1–100 letters, digits, `.`, `_` or `-`, one trailing `.git` dropped; no URL or host); `null` is absent. `gitRef` (`pr:`, branch, tag, commit, tag keywords; a bare number is a PR first) is resolved **in that repository**, and the build is pinned to the resolved commit (a ref that moves before the checkout is not built in its place). Such a build is **never cached** (not read, not stored; `warmCache()` rejects a `fromRepo` with `InvalidArg`; `null` there is accepted at runtime only, as absent), and `output.fromRepo` is the repository's canonical `owner/repo` as GitHub names it (`null` for every other build).

Rejected with `InvalidArg` before anything is looked up: an invalid name (`` `fromRepo`: Invalid repository '…': … ``), `fromRepo` with `repoPath` (one source per build), and a `release:` `gitRef` (release assets are prebuilt: nothing would build that code). Rejected with `InvalidArg` once looked up: a repository that doesn't exist or the token can't see (`` … was not found on GitHub … ``; a private one needs a token with access to it), and the project's own repository (`` … drop `fromRepo` to build from it ``). After the clone, code that is not the project's (its identity files missing at the built commit) rejects with `InvalidArg` before any build script runs.

A repository of the project repository's owner (`wp-media`) is trusted: no approval, credentials kept. Any other owner's is untrusted: `SourceRepoNotTrusted` (`err.repo`, `err.commit`; nothing cloned or run) unless `approvedForkCommit: err.commit` or `trustFork: true` approves it; an `approvedForkCommit` that is not the commit `gitRef` resolves to now rejects with `SourceRepoApprovalStale` (`err.repo`, `err.approved`, `err.current`). Approved builds run without the credential variables. A PR inside the repository whose head is another owner's is still a fork PR (`ForkNotApproved`). The token goes to git only when GitHub says the repository is private.

**Advisory forks:** they are private, so the configured token must be able to read the fork (verified only with a `gh` OAuth token of a user with access to it; classic and fine-grained personal access tokens are unverified); without access the build rejects with `InvalidArg` (`` … was not found on GitHub … ``). GitHub's docs say publishing the advisory deletes the fork, so build before then.

```ts
const output = await apvm.build({ project: 'wp-rocket', gitRef: 'pr:3', outputDir: '/tmp/output', fromRepo: 'wp-media/some-private-fork' });
console.log(output.fromRepo, output.fromCache); // 'wp-media/some-private-fork' false
```

#### Licenses

`license: '<name>'` puts a stored WP Rocket license into the delivered zip, so that the site it is installed on is licensed. Only `wp-rocket` takes one. The name is the one you chose when you stored it with the [CLI](../cli/README.md#license-command) (there is no way to store one from Node.js):

```sh
apvm license add reseller --email qa@example.test   # asks for the key
```

```ts
const output = await apvm.build({ project: 'wp-rocket', gitRef: 'pr:456', outputDir: '/tmp/output', license: 'reseller' });
console.log(output.license, output.result.artifacts[0].filename); // 'reseller' 'wp-rocket-3.23.5-licensed-reseller.zip'
```

- **The zip holds the key: do not share it.** Its name says so, and on Unix only you can read it (`0600`). Building and caching never see the license: `output.fromCache` works as without one, whichever license was used before.
- **Where licenses are read:** `APVM_LICENSES` (from the calling thread's `process.env` at each call; set and non-empty), else `~/.apvm/licenses.json`.
- **The CLI's default license (`apvm license default`) is never used here:** without `license`, `build()` and `installBuild()` add none, also on a terminal. Managing licenses stays the CLI's.
- **Refused with `InvalidArg`** before anything is built or any site is reached: a name that is not stored, a project that takes no license, a license file that is broken, a link or open to other users, and a call that holds the key of any stored license in another place (any text option but a known `project`, for `installBuild()` also a target's id or a field's name; any case): it would show in events, logs, file names and the cache. If a branch or a folder contains a key by chance, use the commit or pull request, or another folder. With a `license`, the file is read before any other option is refused (but for a wrong type in `build()`, which throws). An error never repeats the name you gave (it may be a key) or a value that holds a key, nor holds an email. A file that cannot be read, and an `outputDir` in the cache directory, are `GenericFailure`. `warmCache()` rejects a `license` (`null` is accepted at runtime only, as absent); `buildFrom*()` have no such option.
- **`installBuild()`** takes it too, also with `dryRun` (then only checked). The temporary directory, where it builds, must not be in the cache directory (`InvalidArg`). Its events and its run log have the license's name, but not the package's SHA-256, from which someone with the license's email and the same build can guess the key. **`report.packages[].sha256` has it**, and so does the message of an `upload_corrupted` item: keep both to yourself. `install()` of a licensed zip logs the hash as for any zip.
- **Leftovers:** the zip `installBuild()` builds is removed once the run ended. A `process.exit()` or a kill during the run leaves it, key included, in a private folder `apvm-deploy-*` of the temporary directory: a later `installBuild()` or `apvm wp install` of a build removes it after 24 hours; on Windows, delete it by hand. During an upload or install, the zip can stay on the server too (`apvm.*` in the site's temporary directory, readable only by the plugin files' owner), until an install on that site a day later.
- **What WP Rocket does with it:** constants in `wp-config.php` win. On the first admin page after an install or a version change it checks the key, saves it and deletes the file from the site (not on a multisite).
- **Over the same version** (`ifInstalled: 'replace'`, often a PR's build) it checks nothing: a site without a license, or with one of another email, is unlicensed until WP Rocket's settings are saved; with the same email, the new key is used at once and the file stays. A new version with the same email keeps the old key. To start afresh, use `ifInstalled: 'reinstall'`: it deletes WP Rocket's data, the old license included (on a multisite, only that of the target site).

#### Convenience Methods

| Method | Equivalent `gitRef` |
|--------|---------------------|
| `buildFromPr(project, prNumber, outputDir, version?, variants?, onProgress?, options?)` | `pr:{prNumber}` |
| `buildFromBranch(project, branch, outputDir, version?, variants?, onProgress?, options?)` | `branch:{branch}` |
| `buildFromTag(project, tag, outputDir, version?, variants?, onProgress?, options?)` | `tag:{tag}` |
| `buildFromCommit(project, commit, outputDir, version?, variants?, onProgress?, options?)` | `commit:{commit}` |

All return `Promise<JsBuildOutput>`. `options` is `{ container?: boolean | null }` (see [Builds in a container](#builds-in-a-container)); anything but a plain object, and any other key, throws `InvalidArg`. `build()` has all the others, such as `signal`.

### Cache Warming

#### `apvm.warmCache(options, onProgress?): Promise<JsBuildOutput>`

Runs the **same pipeline** as `build()` — resolve the ref, reuse whatever is already cached, and build or download only what is missing — then stores everything into the cache (when it is on and usable). The one difference is that it delivers **nothing** to an output directory; its purpose is to prime the cache so a later `build()` of the same reference is an instant hit.

`WarmOptions` is deliberately smaller than `BuildOptions`: there is **no `outputDir`** (nothing is delivered) and **no `noCache`** (warming _is_ a cache operation).

```ts
// Prime the cache for WP Rocket's develop branch (no output directory).
await apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop' });

// A later build of the same ref is then served entirely from the cache.
const output = await apvm.build({
  project: 'wp-rocket',
  gitRef: 'branch:develop',
  outputDir: '/tmp/output',
});
console.log(output.fromCache); // true
```

The returned `JsBuildOutput` describes what was warmed. Each artifact's `origin` distinguishes what was already cached (`"cache"`) from what had to be `"built"` or `"downloaded"` to warm it; each `path` is the file inside the cache, not in an output directory.

`warmCache()` also resolves when the cache is off, unusable or refuses the write (e.g. a full disk). A `warning` event then says why, and the `path` of an artifact that was not stored names a temporary file that is already removed. So an artifact is cached only if its `path` exists: `output.result.artifacts.every((a) => existsSync(a.path))`. To know beforehand whether the cache is usable, call `apvm.cacheStatus()` (`state` is `'active'`).

### Cache Maintenance

`ApvmCache` maintains the artifact cache from Node, at parity with `apvm cache` (one shared implementation in `apvm-core`, so both behave the same).

```ts
import { Apvm, ApvmCache, JsCleanTarget } from 'apvm-napi';

const apvm = await Apvm.create({});
const cache = apvm.cache();                                // the cache this instance builds into
const other = ApvmCache.open({ cacheDir: '/var/cache/apvm' }); // standalone: no GitHub client needed

await cache.clean({ olderThan: '30d', project: 'backwpup', target: JsCleanTarget.Builds });
const issues = await cache.verify({ checksum: true });     // [] = healthy
if (issues.length > 0) await cache.gc({ checksum: true }); // removes what it can (see gc below)
```

| Method | CLI | Resolves with |
|---|---|---|
| `ApvmCache.open(config?)` | — | a handle (synchronous) for `cacheDir` — default `~/.apvm/cache`, `APVM_CACHE_DIR` wins — made absolute |
| `apvm.cache()` | — | a handle (synchronous) for the directory the instance builds into, fixed at `create()` |
| `cache.dir()` | — | the directory (synchronous) |
| `cache.info()` | `cache info` | `JsCacheUsage` |
| `cache.clean(options?)` | `cache clean` | `JsCleanReport` — no options removes everything |
| `cache.clear()` | `cache clear` | `JsCleanReport` — no prompt: the call is the consent |
| `cache.gc(options?)` | `cache gc [--checksum]` | `JsGcReport` — removes missing/damaged entries; keeps files it cannot read (listed in `failures`) |
| `cache.verify(options?)` | `cache verify [--checksum]` | `JsVerifyIssue[]` — resolves with the issues, never rejects for them |
| `cache.repair()` | `cache repair` | `JsRepairReport` — a no-op on a healthy cache |
| `apvm.cacheStatus()` | — | `JsCacheStatus` |

**Behavior**

- **Independent of `cacheEnabled`:** a disabled cache can still be inspected and cleaned. Creating a handle touches nothing on disk.
- **No cache yet:** a missing or empty directory resolves every method with an empty report and creates nothing. `info().exists` is `false` then — often a sign of the wrong `cacheDir`.
- **Only its own directories:** a cache is created only in a missing or vacant directory (nothing but `.DS_Store` / `Thumbs.db` / `desktop.ini`) — `Apvm.create()` on a directory holding other files reports `cacheStatus()` `unavailable` and writes nothing there — and store-shaped data without the cache's `.apvm.lock` file is someone else's, whatever its `apvm.db` holds: every method rejects with `GenericFailure` ("not an apvm cache"), changing nothing.
- **Strict options**, because `clean()`'s default removes everything: a non-object or an object that is not plain (a class instance, a `Map`, `Object.create(defaults)` — options are read from own properties only, so inherited ones would be ignored), an unknown key (`dryrun`), a wrong type, or — for `clean()` — a key set to `undefined` / `null` rejects with `InvalidArg` instead of falling back to a default. Omit a key to leave it unset. `ApvmCache.open()` reads its config the same way (it throws), so `{ cacheDir: process.env.UNSET }` cannot silently open the default cache.
- **Validation first:** bad options reject with `InvalidArg` whatever the disk state, even on a corrupt cache.
- **Relative `cacheDir`:** made absolute when the handle (or the `Apvm`) is created, so a later `process.chdir()` changes nothing. `~` is not expanded.
- **Threading:** each call runs on the blocking pool with its own store, closed before the promise settles. At most one call per CPU runs at a time (the rest wait), so maintenance cannot starve builds. Calls are safe alongside builds on the same cache.
- **Snapshots:** `verify()` may report as `missing` an entry that a concurrent `clean()` or `clear()` removed meanwhile; `gc()` re-checks before deleting.
- **Interrupted repair** (the process exited mid-way): the cache is left needing repair — `CacheCorrupted`, and `gc()` refuses — never half-indexed. Run `repair()` again.
- **Repair never swaps the database file:** it keeps a copy and resets the file in place, so other processes using the cache cannot be crashed by it, and see the repaired index. A database file SQLite can no longer read is only reset once nobody has it open: while a build in this or another process holds it, `repair()` rejects with a `GenericFailure` ("in use…"), nothing changed; idle `Apvm` instances hold no handle.
- **One copy of the addon per process:** two copies (a duplicated dependency, a bundler copying the `.node` file) link two SQLite libraries whose file locks cannot see each other, which corrupts or crashes on a shared cache. The second copy's `Apvm.create()`, `Apvm.createWithTokenResolution()` and `ApvmCache.open()` throw `GenericFailure`; deduplicate the dependency. (A copy loaded only inside a worker thread is not detected, and where `globalThis` is frozen or sealed the guard cannot record anything and is skipped.)
- **Self-healing instances:** each build (and `cacheStatus()`) opens the cache afresh and closes it when done, so after a `repair()` from anywhere (this process, the CLI, another process), `Apvm` instances using that cache resume caching on their next build, and damage made meanwhile is reported. Nothing needs re-creating. `cacheStatus()` reflects whether the database *opens*: a database that opens but has unreadable rows reports `active` while the maintenance methods reject with `CacheCorrupted`.

**Error codes.** Every method reports errors by rejecting with an `Error` that has a `message` and a `code` (its `stack` has no JavaScript frames: it is created on the event loop when the work finishes). Only `ApvmCache.open()` is synchronous; it throws `InvalidArg`. An exception thrown by the options object itself while it is read (a getter, a `Proxy` trap) propagates synchronously, unchanged.

| `err.code` | When | Remedy |
|---|---|---|
| `CacheCorrupted` | The database is corrupt, has unreadable rows, or is missing / blank while cached builds remain (every method but `repair()`) | `await cache.repair()`, then retry |
| `InvalidArg` | Bad options (see *Strict options*), a bad `olderThan` (e.g. `30y`) or `project` (e.g. `Bad/Name`), or an empty cache path | Fix the input |
| `GenericFailure` | Anything else: I/O, someone else's data in the directory, a newer apvm's database. `repair()` never rejects with `CacheCorrupted`, so the recipe below cannot loop | Report it |

```ts
let usage;
try {
  usage = await cache.info();
} catch (e) {
  if ((e as { code?: string }).code !== 'CacheCorrupted') throw e;
  await cache.repair(); // keeps a copy, resets the database in place, re-indexes builds on disk
  usage = await cache.info();
}

const status = await apvm.cacheStatus(); // { state: 'active' | 'disabled' | 'corrupted' | 'unavailable', reason? }
```

While caching is on but the cache is `corrupted` or `unavailable`, every build still succeeds, uncached, and emits one `warning` progress event with the reason.

### Site Inventory

`SiteInventory` reads and edits the site inventory — servers, the WordPress sites on them, groups of sites, default SSH settings — in the CLI's file, `~/.apvm/inventory.json`. `APVM_INVENTORY` (read from `process.env` at each call; set and non-empty) points it elsewhere, e.g. at a temp file in tests. The rules (allowlists, references, locking, atomic `0600` writes) are `apvm-sites`', shared with the CLI.

```ts
import { JsOwnershipPolicy, SiteInventory } from 'apvm-napi';

// One locked step: load → fn → save. Concurrent updates (threads, workers,
// processes, the CLI) all land; it never conflicts.
SiteInventory.update((inventory) => {
  inventory.upsertServer({ id: 'eu-1', host: '203.0.113.10', ssh: { user: 'ubuntu' } });
  inventory.upsertSite({ id: 'shop', server: 'eu-1', path: '/var/www/shop', ownership: JsOwnershipPolicy.Check });
  inventory.upsertGroup({ id: 'qa', sites: ['shop'] });
});

// Or keep it in memory: save() refuses to overwrite another process's edit.
const inventory = SiteInventory.load();
inventory.upsertServer({ ...inventory.servers()[0], notes: 'primary' });
try {
  inventory.save();
} catch (e) {
  if ((e as { code?: string }).code !== 'InventoryChanged') throw e;
  // Someone saved meanwhile: load again, reapply the change, save.
}
```

| Member | Does |
|---|---|
| `SiteInventory.load(path?)` | Load `path`, else `APVM_INVENTORY`, else `~/.apvm/inventory.json`. A missing file is empty; nothing is created |
| `SiteInventory.empty()` | An empty inventory tied to no file |
| `SiteInventory.update(fn, path?)` | Load, call `fn(inventory)`, save what it left, all under the file's lock; returns the object `fn` got, tracking the file |
| `inventory.path` | The file it was loaded from or last saved to (absolute), or `null` |
| `inventory.readOnly` | Written by a newer apvm: readable, never changed or saved |
| `defaults()` / `setDefaults(d)` | Settings every server inherits (`{}` clears them) |
| `servers()` / `upsertServer(s)` / `removeServer(id, cascade?)` | Servers; a server with sites is removed only with `cascade` (its sites go too) |
| `sites()` / `upsertSite(s)` / `removeSite(id)` | Sites; a removed site leaves its groups |
| `groups()` / `upsertGroup(g)` / `removeGroup(id)` | Groups; their sites stay |
| `save(path?, { force? })` | Write the file; returns the absolute path. Without `force: true` (absent, `undefined`, `null` or `false`), the save is guarded |

**Behavior**

- **Records** are plain objects in the camelCase form of `inventory.json` (`identityFile`, `wpCli`, `commandTimeoutSecs`, …); unset settings are absent. `upsert…()` replaces the whole record: spread the current one to change a field. The accessors return copies. `remove…()` returns `false` when there is no such record.
- **`wpUser`** (the WordPress user WP-CLI acts as): a login, email or ID as a string (`'7'`, not `7`), or `false` for none; unset, apvm picks the lowest-ID eligible administrator on every run. `true`, a number (a whole one up to `Number.MAX_SAFE_INTEGER` with the hint `quote it: "7"`) or any other type throws `InvalidArg`.
- **Strict input:** a record must be a plain object; an unknown key (a typo such as `owenrship`), a non-enumerable own key (`Object.defineProperty` without `enumerable: true`), a wrong type, or a number that is not a whole number in the field's range (`port: 70000`, `22.5`) throws `InvalidArg` instead of being ignored or truncated. Symbol keys are ignored. A list field (`wpCli`, a group's `sites`) must be a plain array: an own property other than its items (`Object.assign(['wp'], { extra: 1 })`) throws `InvalidArg`. `undefined` / `null` leave an optional field unset. Then the library's rules apply (ids, hosts, paths, `wpCli` shape, …): `InvalidArg`, with every problem listed. A refused edit changes nothing.
- **Strings** are converted to UTF-8 as Node-API does: a lone UTF-16 surrogate (`'\uD800'`) becomes U+FFFD (`�`). Fields limited to ASCII (ids, hosts, users, SSH paths, …) then refuse it; names, notes, remote paths, and an inventory path argument keep U+FFFD in its place.
- **No lost edits:** an object remembers what its file held when it was loaded or last saved. `save()` writes only if the file still holds exactly that, or, for any other file (including `empty()`'s first save), only if it does not exist: otherwise it throws `InventoryChanged`, the file is left as it is, and the object keeps its changes: load again, reapply them, save. After a save the object tracks what it wrote, so saves chain. `save(path, { force: true })` replaces the file whatever it holds (restoring a backup over a damaged file), **discarding** any change another process made; it never replaces an inventory written by a newer apvm, with the code `update()` gives for that file (`InventoryReadOnly` when this apvm reads it, else `InventoryUnsupported`): to restore a backup over one, move the file aside by hand first. To check that, a forced save reads the file first: one this process cannot read (no read permission) is refused with `InventoryIo` (make it readable or move it aside). A `version` that is not a whole number up to 4294967295 (`"2"`, `2.0`, `-2`) makes the file damaged, so it is replaced; with duplicate `version` keys the last one counts. Paths are compared once made absolute, not resolved, so the same file through a symbolic link (`/tmp` vs `/private/tmp` on macOS) counts as another file: refused, never overwritten.
- **`update(fn)`** must be synchronous: a function returning a promise, or any other thenable (an object or function with a callable `then`), throws `InvalidArg`; the promise's rejection is handled, so an `async` `fn` that throws never becomes an unhandled rejection. The handler is attached with the `Promise.prototype.then` captured when the addon was loaded (in each thread), so a promise subclass that overrides `then` or `catch`, or code that replaces `Promise.prototype.then` later, cannot prevent it; only a subclass whose constructor (`Symbol.species`) throws can, and a replacement made *before* the addon loaded is what gets captured. If `fn` throws, its exception propagates unchanged. The file is written only when `fn` returns, is not refused, and changed something; `update()` never throws `InventoryChanged` (it reads and writes under one lock). When `update()` writes nothing, the object `fn` received still holds `fn`'s edits and tracks the file as `update()` read it: if `fn` kept it, its `save()` is guarded like any save. Keep `fn` quick: other writers wait for it. Inside `fn`, saving or updating the **same** file waits for the lock `update()` holds and throws `InventoryLocked` after 10 s (never a deadlock; the message says why); other files are fine.
- **Synchronous, by design:** `update(fn)` has to call `fn` on the JS thread while it holds the lock, and the file is a few kilobytes. A writer blocks the event loop while another process holds the lock: at most 10 s, which only a stuck process reaches.
- **Paths** (an argument or `APVM_INVENTORY`) must name a file: empty, or ending with a separator, `.` or `..`, is refused (`InventoryIo`), checked as given, like the CLI. So is a file name ending with `.` or a space, on every platform: Windows drops those when opening the file but not from the lock file's name, so two spellings would lock different files. Relative paths are then made absolute, so a later `process.chdir()` changes nothing. Links are never resolved. On Unix, `.` components and doubled separators are dropped and `..` stays as written; on Windows the path is normalized (`.` and `..` resolved, `/` turned into `\`, and the current drive added to a path rooted without one). `~` is not expanded. A worker thread's `process.env` is its own: setting `APVM_INVENTORY` there affects that worker only.
- **Files:** written atomically, `0600`, in directories created `0700`, under a lock file `inventory.json.lock` that is never removed. A symbolic link, a directory or a special file at the path, or a path that names no file, is refused (`InventoryIo`) before anything is created. Any other refused write leaves the inventory's content untouched, but the lock file and missing directories may already exist (a busy lock, or a change seen only once the lock is held).

**Error codes** (thrown synchronously, as `Error`s with a `code`; an exception thrown by an argument itself while it is read, e.g. a getter, propagates unchanged):

| `err.code` | When |
|---|---|
| `InvalidArg` | A bad argument or record, a value the inventory rules refuse, or a server still holding sites (without `cascade`) |
| `InventoryChanged` | `save()`: the file changed since this object loaded or saved it; the file is left as it is |
| `InventoryLocked` | Another writer held the lock for 10 s (or a same-file save/update inside an `update()` callback) |
| `InventoryReadOnly` | A change to, or save of, an inventory written by a newer apvm, or a forced save over one |
| `InventoryInvalid` | The file is not a valid inventory (each problem is listed with its location, e.g. `sites[0].server`) |
| `InventoryUnsupported` | The file was written by a newer apvm in a form this one cannot read (also refusing a forced save over it): upgrade |
| `InventoryIo` | The file, its lock or its directory cannot be read, written or created, or is not a regular file |

### Site Manager

`SiteManager` works on the inventory's WordPress sites over SSH (system OpenSSH): probe them, list their plugins, query and assert plugin states, install plugin zips (and, through `apvm.installBuild()`, apvm builds), activate, deactivate, uninstall, reset, delete or check the ownership of plugins, and run WP-CLI commands. It is the CLI's `apvm site test` and `apvm wp list|status|is-installed|is-active|install|activate|deactivate|uninstall|reset|delete|ownership|run`, through the same library (`apvm-sites`), so the CLI reference applies for behavior, codes and run logs: [`references/sites.md`](../../.claude/skills/apvm-cli/references/sites.md).

```ts
import { JsExpectedState, SiteManager } from 'apvm-napi';

const sites = SiteManager.create({ logDir: '/var/log/apvm' }); // or apvm.sites({ … })
const probe = await sites.probe({ sites: ['shop'] });
console.log(probe.sites[0].probe?.wpUser); // { id: 1, login: 'admin', source: 'picked' } | null

const list = await sites.listPlugins({ groups: ['qa'] }, { project: 'backwpup' }, (err, event) => {
  if (!err && event.type === 'site_step') console.log(`${event.site}: ${event.step}`);
});
const status = await sites.status(
  { allSites: true },
  { slugs: ['backwpup-pro'] },
  { expect: JsExpectedState.Active, variant: 'pro-en' },
);
if (!status.ok) console.table(status.rows); // verdict: 'met' | 'not_met' | 'undetermined'

try {
  if (await sites.isActive('shop', 'backwpup-pro')) console.log('active');
} catch (e) {
  if ((e as { code?: string }).code !== 'Undetermined') throw e; // the site could not be checked
}

const plan = await sites.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }, { dryRun: true });
if (plan.dryRun && plan.ok) {
  const result = await sites.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] });
  for (const site of result.sites) for (const item of site.items) console.log(site.site, item.plugin, item.outcome, item.code);
}
```

| Member | Does |
|---|---|
| `SiteManager.create(options?)` | A manager with apvm's own plugin knowledge (BackWPup's variants and family). Synchronous |
| `apvm.sites(options?)` | The same, with this instance's projects |
| `apvm.installBuild(sites, targets, options, onEvent?, onBuild?)` | `apvm wp install <PLUGIN> <GIT_REF>`: build, then install the build's packages, see below |
| `probe(targets, onEvent?)` | Each site's probe (`apvm site test`): login user, who WP-CLI runs as, WordPress, the WordPress user (`wpUser`: `{ id, login, source: 'picked' \| 'configured' }` or `null`), capabilities, warnings. Never retried |
| `listPlugins(targets, filter?, onEvent?)` | Each site's plugins (`apvm wp list`), with `variant` (`pro-en`, or `pro-?` with `variantKnown: false`). `filter`: `{ slugs?, project?, status? }` |
| `status(targets, plugins, options?, onEvent?)` | One row per site × plugin, absent ones included (`apvm wp status`). `plugins`: exactly one of `{ slugs }`, `{ project }`, `{ all: true, exclude? }`; `options`: `{ expect?, version?, variant?, ownership? }`; `ownership: true` also checks each installed plugin's files (`apvm wp status --ownership`, report only): a mismatch is `not_met`, a check that cannot run (policy `off`, …) `undetermined`; the row's `ownership` is the check (`null` when none ran) |
| `isInstalled(site, slug)` / `isActive(site, slug, { network? })` | `true` / `false`; rejects `Undetermined` when the site cannot tell |
| `install(targets, options, onEvent?)` | `apvm wp install --zip`. `options`: `{ zips (at least one path), ifInstalled? ('fail' (default) \| 'skip' \| 'replace' \| 'reinstall', `JsIfInstalled`), activate?, network? / keepSiblings? (need activate), healthCheck? (default true), allowFileMods?, dryRun?, lockWaitSecs? }`, see below |
| `activate(targets, plugins, options?, onEvent?)` | `apvm wp activate`. `options`: `{ network?, keepSiblings?, healthCheck? (default true), dryRun?, lockWaitSecs? }`; an active sibling is switched off first unless `keepSiblings` |
| `deactivate(targets, plugins, options?, onEvent?)` | `apvm wp deactivate`. `options`: `{ noLoad?, dryRun?, lockWaitSecs? }` |
| `uninstall(…)` / `deletePlugins(…)` | `apvm wp uninstall` (data and files) / `apvm wp delete` (files). `options`: `{ allowFileMods?, dryRun?, lockWaitSecs? }` |
| `reset(…)` | `apvm wp reset` (data; files kept). `options`: `{ activate?, keepSiblings? (needs activate), allowFileMods?, dryRun?, lockWaitSecs? }` |
| `ownership(…)` | `apvm wp ownership`. `options`: `{ fix?, dryRun?, lockWaitSecs? }`; each item's `ownership`: `{ entry, expected, findings, repairs, commands, repairAllowed, mirrorRoot, precaution }` (`precaution`: what `commands` need, `null` without any). On a site whose policy is `off` the items are `skipped` (no lock, no check) |
| `SiteManager.classifyWp(args)` | What a WP-CLI command may do (`apvm wp run`'s classifier): `{ classification: 'read-only' \| 'may-write' \| 'refused', needsConfirmation, refusal: { message, index } \| null }`. Synchronous, pure |
| `runWp(targets, args, options?, onEvent?)` | One WP-CLI command per site (`apvm wp run`), see below |

- **Options:** `inventory` (a `SiteInventory`, whose records are copied, or a file path; default `APVM_INVENTORY`, else `~/.apvm/inventory.json`, read once), `controlDir` (shared SSH connections; default `~/.apvm/ssh-mux`, the CLI's), `jobs` (sites at once, 1–32, default 4; at most 4 per server), `logDir` (a directory: each call writes one `0600` run log `<time>-<operation>.log` (`-2`, `-3`, … for a later same-second run of the same operation), the newest 50 kept; default none). Read strictly, as the inventory's records. Create a new manager after editing the inventory.
- **Targets:** `{ sites?, groups?, servers?, allSites? }`; at least one, every id known to the inventory.
- **Resolve vs reject:** a promise resolves with a report whenever work ran: each site in inventory order, `ok`, `attempts`, and on failure `error: { code, message }` with the snake_case codes of the CLI's `--json` (`ssh_unreachable`, `not_wordpress`, …; [all codes](../../.claude/skills/apvm-cli/references/sites.md#all-error-codes)). Rejections use PascalCase `err.code`s (below). Reads (`listPlugins`, `status`, `is*`) retry a connection failure twice (after 1 s and 3 s). Reports carry `warnings` (the selection's, and a run log that could not be written) and `log` (its path, or `null`). Text from the sites is their own, as are an install's package fields read from the zips (`packages[].name`/`version`, the package warnings): escape them before printing them to a terminal.
- **Events:** `onEvent(err, event)` receives `{ type, … }`: `run_started` (`sites`), `site_started`, `site_step` (`step`), `site_retrying` (`code`, `attempt`, `attempts`, `delayMs`), `command` (`command`: `{ command, exit, exitCode, stdout, stderr, …Truncated, elapsedMs }`), `site_warning` (`message`), `site_finished` (`ok`, `code`, `message`), `run_finished` (`done`, `failed`). Best-effort: what the callback throws is ignored.
- **Lifecycle methods:** plan (probe and read each site), then apply: each site under its site lock, every step verified, never retried. No method asks: the call is the intent, and `dryRun: true` resolves with the plan (`JsPlanReport`, `dryRun: true`: per site `wpUser` and `items` `{ plugin, now, disposition, code, message, steps, notes }`, then `failed` sites; `ok` = nothing blocked, no site failed) instead of the result (`JsReport`, `dryRun: false`; a literal `dryRun` narrows the promise's type: per site `ok`, `filesChanged`, `wpUser` (the acting user), `error`, `items` `{ plugin, outcome (done | no-op | skipped | blocked | failed | unknown), code, message, stepsDone, failure, switchedOff, notes, warnings, ownership }`). The shapes are the CLI's `--json` (schema 1) in camelCase, without `schema` and the plan's `confirmation`; notes and warnings are `{ kind, message }` (`targets` for the selection, `run_log` for the log). An item that could not be done is its `outcome`/`code`, never a rejection. `lockWaitSecs` (0–86400, default 60; the CLI's `--lock-wait`): how long a site waits for a busy site lock, else its items are `site_locked`. `filesChanged` (per site and report): a file-changing step ran; where PHP-FPM's OPcache does not check timestamps, reload PHP-FPM (the CLI prints this note; apvm never resets OPcache, [why](../../.claude/skills/apvm-cli/references/sites.md#opcache)).
- **Multisite:** as the CLI: a network-only plugin is activated network-wide without `network: true` (`network: true` on a single site blocks every item, `invalid_input`); before `uninstall()`, `reset()`, `deletePlugins()` and an `install()` reinstall's uninstall, each other site of the network that activated the plugin on its own gets a `deactivate_subsite` step in the plan (`subsite: { id, url }`; run with that site's `--url`, then verified; a reinstall does not activate it there again). Right before each removal the network is read again (a site that activated the plugin since the plan: `state_drifted`, nothing removed). `network: true` over a site activation widens it (`activate()`, and `install()`'s `replace` and `reinstall`). A switch beyond this site (a network-active sibling, or a network activation's sibling on other sites, `deactivate_subsite` steps) is the CLI's `network_switch` confirmation reason, accepted by the call unless `keepSiblings`; the `switch` note names the sites that keep a network-wide switched sibling (their own activation). Before a network activation that switches siblings, they are read again (a sibling active since: `state_drifted`, nothing activated). A restore widened to the network (`reset({ activate: true })`, or a reinstall, of a network-only plugin active on this site alone) is the plan's warning `network_only_restore`. No method asks (a call is the intent). A zip's headers are known at the call, so an `install()` plan never changes once bound; only `installBuild()` binds packages the plan did not know (below).
- **`install`:** each zip is inspected locally first, in order (one plugin folder, its headers, its variant: the CLI's rules); the first refused one rejects with `PackageInvalid` before any site is reached. Then per site, under its lock: every package is uploaded to a private staging directory and verified (SHA-256, or size with a `no_checksum_tool` site warning) before the first step, installed (`wp plugin install <staged> [--force]`), verified (main file and version), owned like the plugins directory, with `activate` activated in `Requires Plugins` order (an active sibling switched off first unless `keepSiblings`) and boot-checked; staging is removed afterwards (left, with a warning, after a command in flight). Where the plugin is installed: `fail` blocks (`already_installed`), `skip` skips, `replace` replaces files (data and active state kept; the same version is `done` with a `replace_unconfirmed` warning), `reinstall` deactivates, uninstalls (data and files), installs and re-activates. A package whose `Requires PHP` / `Requires at least` the site does not meet is blocked (`requirements_unmet`); `DISALLOW_FILE_MODS` blocks (`file_mods_disallowed`) unless `allowFileMods`. Nothing asks: the call accepts what the CLI confirms (`replace`, a reinstall's `uninstall`, a sibling's `switch`, a `network_switch`, a `network_restore`); `dryRun: true` shows them in the plan and uploads nothing. Both reports add `packages` (`[{ plugin, name, version, variant, variantKnown, file, size, sha256 }]`, empty for the other methods) and the packages' warnings to `warnings` (`package_symlinks`, `package_several_plugin_files`, `package_ambiguous_variant`, with `file`). Unlike the CLI's path as typed, both `file`s are the absolute path as resolved at the call: a relative one joined to `process.cwd()`, `..` and symlinks kept. The run log lists each package as the CLI does (`package <n>: zips[<i>] '<file>' slug … variant … version … size … sha256 …`, a `'` in the path written `'\''`).
- **`installBuild`:** `sites` is a `SiteManager` (`apvm.sites()`); `options` are `install()`'s but `zips`, plus `project`, `gitRef` (as `build()` takes it), `variants` (required for a project with several: BackWPup's `free`, `pro-de`, `pro-en`), `version?`, `noCache?`, `allowBindConfirmations?`, `approvedForkCommit?`, `trustFork?` (`build()`'s fork approval, [same rules](#build-methods); both together: `InvalidArg`, before anything is reached; `null` is absent), `repoPath?`, `includeUncommitted?` (`build()`'s [local repository](#build-methods): never cached, same trust check, approved by the two options above; `null` is absent), `fromRepo?` (`build()`'s [other GitHub repository](#other-github-repositories): never cached, approved by the two options above; `null` is absent), `license?` (`build()`'s [license](#licenses): read and checked before anything is reached; `null` is absent), `container?` (`build()`'s [container](#builds-in-a-container); `null` is absent), `buildTimeoutMs?`, `buildStepTimeoutMs?` ([time limits](#time-limits) of the build only, not of the work on the sites; `null` is the default). A limit out of range, a relative `repoPath`, `includeUncommitted: true` without it, an invalid `fromRepo`, `fromRepo` with `repoPath`, or `fromRepo` with a `release:` `gitRef` rejects with `InvalidArg` before anything is reached (`fromRepo`'s repository is looked up only when the build starts: `dryRun` never does), but the repository itself is opened only when the build starts, after the plan (as `build()` opens it): `dryRun` never opens it, and an unusable path (not a directory, not in a git work tree, bare, …) rejects then with `InvalidArg`, no site changed. The variant rules and `version` (letters, digits, `.`, `_`, `+`, `-`; max 64; without the reserved `+apvm-`: what a build accepts) are checked before anything is reached (`InvalidArg`; two variants of one slug: `VariantConflict`). It plans; `dryRun: true` resolves with the plan and builds nothing (no cache, `gh` or network use). When no site runs a step (all skipped or blocked) it builds nothing and resolves with `{ report, build: null }`. Otherwise it builds once (cache-aware; a `repoPath` or `fromRepo` build: never cached; into a private `0700` directory; build events to `onBuild`, as `build()`'s `onProgress`), binds the packages to the plan, applies it (site events to `onEvent`) and removes the directory: `{ report, build }` (`report`: `JsReport`, `packages` the built ones; `build`: `JsBuildOutput`, its artifact paths gone with the directory). Nothing asks: the call accepts what the plan shows (as `install()`: `replace`, `uninstall`, `switch`, `network_switch`, `network_restore`), but a reason only binding the built packages reveals (a network-only build on a multisite: `network_restore`, or `network_switch`, which `install()` accepts since a zip's headers are known at the plan) rejects with `ConfirmationRequired` (its message names each reason and `allowBindConfirmations: true`), nothing changed, unless `allowBindConfirmations: true` (the CLI asks again). A failed build rejects with the build's error (`GenericFailure`, or `InvalidArg` for a missing token or release, or `ForkNotApproved` / `ForkApprovalStale` or `LocalRepoNotTrusted` / `LocalApprovalStale` or `SourceRepoNotTrusted` / `SourceRepoApprovalStale` for an untrusted fork PR, `repoPath` or `fromRepo` that the options don't approve, with `build()`'s properties and a message ending with how to approve it through `installBuild()`'s options; the build starts after the plan, so that is when `err.commit` is known), and a built zip that does not match its declaration (none, several, another slug) or breaks an inspection rule with `PackageInvalid`; no site changed. The run log records the build (`build: project … ref '…' variants … version … no-cache …`, then ` approval any` / ` approval commit <sha7>` when approved, ` local '<repoPath>'[ +uncommitted]` with `repoPath`, and ` repo '<owner/repo>'` with `fromRepo`, as typed, and ` build-timeout <T>` / ` build-step-timeout <T>` for a limit that is not the default, e.g. ` build-timeout 2 h`, and ` license '<name>'` with `license`, and ` container yes` for a build [in a container](#builds-in-a-container), by option or default, or ` container unless-release` for a version that may be a release) and each built package (`package <n>: build …`, without its SHA-256 for a licensed one); a call that fails after it started ends it with `failed: <code>: <message>` (the snake_case code, as the CLI's) and rejects with the log's path as `err.log` when the log was written whole (no `logDir`: no `err.log`; a log that could not be started or finished: no `err.log`, and why ends the message, `(run log: …)`).
- **`runWp`:** `args` are WP-CLI's arguments, verbatim (no shell; quotes, backslashes, newlines arrive as given; a lone UTF-16 surrogate is refused). Every WP-CLI global parameter except `--url=`, `--user=`, `--skip-plugins`, `--skip-themes`, `--debug`, `--quiet` is refused (`--exec`, `--require`, `--path`, …), as are interactive, editor, long-running and WP-CLI-changing commands (`classifyWp` says why). It runs as the site's identity with its WordPress user (`--user=<id>`, unless `args` carry `--user=`), under the site lock, never retried. `options`: `allowWrites` (required for a `may-write` command), `timeoutSecs` (1–1500; default the site's `commandTimeoutSecs`, clamped to 1500 with a `timeout_clamped` warning), `lockWaitSecs` (as the lifecycle methods'). The report is `apvm wp run --json` in camelCase: `{ operation: 'run', command, classification, ok, exit, sites: [{ site, exit, ok, stdout, stderr, truncated, elapsedMs, wpUser, error, warnings }], warnings, log }`. `exit` is WP-CLI's status (its 255 arrives as 254) or 255 with an `error` when apvm could not run the command or did not see it end (a `timeout` or a lost connection: the outcome is unknown, and a may-write command may have run in part); the report's `exit` is the one site's, else 0 when all are `ok`, else 1. Warnings are `{ kind, message }`: `wp_user_missing`, `timeout_clamped`, the site lock's (`lock_left_in_flight`, …), `same_install`, `targets`, `run_log`. `stdout`/`stderr` are raw: escape them before printing them to a terminal.
- **Host keys:** Node never trusts a new SSH host key: first contact with an unknown server fails that site with `ssh_host_key_unknown`. Trust it once from the CLI (`apvm site test <id> --trust-new-host-key`), or pre-seed the server's known_hosts file (`ssh.knownHostsFile`, else ssh's own).
- **Processes:** every `ssh` a call starts is killed when its worker exits or the process calls `process.exit()`. A lifecycle command in flight then may still have run, and its site lock stays until it expires (30 minutes) or `apvm site unlock` clears it.

**Error codes** (promises reject; `create()` and `sites()` throw):

| `err.code` | When |
|---|---|
| `InvalidArg` | A bad argument or option (wrong type, unknown key (another method's included), refused slug, unknown project, variant, status or target id, `version`/`variant` with `expect: 'absent'`, `keepSiblings` without `activate` on `reset()`, `network`/`keepSiblings` without `activate` or no `zips` on `install()`, `installBuild()`'s variant rules, a relative `repoPath` or `includeUncommitted` without it, an invalid `fromRepo` (or one with `repoPath` or a `release:` `gitRef`), an unsafe `version` (outside letters, digits, `.`, `_`, `+`, `-`, over 64 characters, or with the reserved `+apvm-` in it), a `license` that is not stored, not for the project or in a refused file, a stored license's key in another argument beside it, a time limit out of range or `sites` not a `SiteManager`, `jobs` outside 1–32, a refused WP-CLI command or argument); nothing was reached and no log written. Also `installBuild()`'s unusable `repoPath`, and a `fromRepo` that is missing, hidden from the token or the project's own repository, found when the build starts: no site changed, the run log ends `failed: invalid_input: …` |
| `PackageInvalid` | `install()`: a zip breaks an inspection rule (not a zip, missing, too large, several top-level folders, no plugin header, …; the message names the file and the rule); nothing was reached and no log written. `installBuild()`: a built zip breaks one, or does not match its declaration (none, several, another slug); no site changed |
| `ConfirmationRequired` | `runWp()`: a `may-write` command without `allowWrites: true`; nothing was reached and no log written. `installBuild()`: binding the built packages added a confirmation reason (named in the message) without `allowBindConfirmations: true`; no site changed, and the run log (`err.log`, when written) ends `failed: confirmation_required: …` |
| `VariantConflict` | `installBuild()`: two `variants` install to one slug (a site holds only one); nothing was reached |
| `ForkNotApproved`, `ForkApprovalStale`, `LocalRepoNotTrusted`, `LocalApprovalStale`, `SourceRepoNotTrusted`, `SourceRepoApprovalStale` | `installBuild()`: `gitRef` is an untrusted fork PR, or `repoPath` / `fromRepo` an untrusted repository, the options don't approve (retry with `approvedForkCommit: err.commit` or `trustFork: true`; stale: `approvedForkCommit: err.current`); `build()`'s [properties](#build-methods); no site changed, and the run log ends `failed: not_approved: …` |
| `BuildTimedOut` | `installBuild()`: the build reached a [time limit](#time-limits) (`err.timeoutMs`, `err.step`); the message names the option to raise (`buildTimeoutMs`, `buildStepTimeoutMs`); no site changed, and the run log ends `failed: build_timed_out: …` |
| `ContainerUnavailable`, `ContainerFailed` | `installBuild()`: the build cannot run [in a container](#builds-in-a-container), or did not end well there (`err.reason`, `err.engine`); no site changed. Once the run log started, it ends `failed: container_unavailable: …` or `failed: container_failed: …` |
| `Undetermined` | `isInstalled()` / `isActive()`: the site could not be checked, or the plugin cannot be told; never answered `false`. The message names the cause and `probe()` to diagnose it |
| `InventoryInvalid`, `InventoryUnsupported`, `InventoryIo` | `create()` / `sites()` loading the inventory file |

### Release Download Methods

These methods download pre-built assets directly from GitHub Releases, bypassing the clone → build pipeline entirely. The version is always derived from the release tag — there is no `version` parameter.

#### `apvm.downloadRelease(project, tag, outputDir, variants?, onProgress?): Promise<JsBuildOutput>`

Downloads assets from a specific release tag.

```ts
// Minimal
const output = await apvm.downloadRelease('backwpup', '5.6.8', '/tmp/output');

// With variant filter and progress
const output = await apvm.downloadRelease(
  'backwpup',
  '5.6.8',
  '/tmp/output',
  ['free', 'pro-en'],
  (err, event) => {
    if (err || !event) return;
    console.log(event.type, event.message);
  },
);
```

#### `apvm.downloadReleaseBySelector(project, selector, outputDir, variants?, onProgress?): Promise<JsBuildOutput>`

Downloads assets using a [`JsReleaseSelector`](#jsreleaseselector) keyword instead of a literal tag. Useful when you always want the latest or previous release without knowing the exact tag in advance.

```ts
import { Apvm, JsReleaseSelector } from 'apvm-napi';

// Latest stable release (non-prerelease, non-draft)
const output = await apvm.downloadReleaseBySelector(
  'backwpup',
  JsReleaseSelector.LatestStable,
  '/tmp/output',
);

// Previous stable release with progress
const output = await apvm.downloadReleaseBySelector(
  'backwpup',
  JsReleaseSelector.PreviousStable,
  '/tmp/output',
  undefined,
  (err, event) => {
    if (err || !event) return;
    if (event.type === 'phase_started') {
      console.log(`[${event.phase}] ${event.message}`);
    }
  },
);
```

### Supported `gitRef` Values

The `gitRef` field in `BuildOptions` supports all the same formats as the CLI:

**Automatic detection:**

| Input     | Resolved as                                                |
|-----------|------------------------------------------------------------|
| `"123"`   | PR #123 (or branch if PR doesn't exist)                    |
| `"develop"` | Branch name                                              |
| `"v1.0.0"` | Tag (if exists) or branch                                |
| `"abc1234"` | Commit SHA (7–40 hex characters)                         |
| `"5.6.8"` | GitHub Release (if plugin supports it), else tag/branch    |

**Explicit prefixes:** `"pr:123"`, `"branch:main"`, `"tag:v1.0.0"`, `"commit:abc1234"`, `"release:5.6.8"`

**Special keyword refs:**

| Keyword                      | Resolves to                                              |
|------------------------------|----------------------------------------------------------|
| `"tag:latest-stable"`        | Latest tag excluding `-alpha`, `-beta`, `-rc`            |
| `"tag:previous-stable"`      | Previous stable tag                                      |
| `"tag:latest"`               | Very latest tag (including prereleases)                   |
| `"tag:previous-latest"`      | Tag right before the latest                              |
| `"release:latest-stable"`    | Latest stable release (non-prerelease, non-draft)        |
| `"release:previous-stable"`  | Previous stable release                                  |
| `"release:latest"`           | Very latest non-draft release                             |
| `"release:previous-latest"`  | Previous non-draft release                               |

### Types

#### `ApvmConfig`

```ts
interface ApvmConfig {
  cacheDir?: string;      // Artifact cache base dir (default: ~/.apvm/cache)
  cacheEnabled?: boolean; // Whether the artifact cache is active (default: true)
  githubToken?: string;   // GitHub PAT (required for private repos)
  container?: boolean;    // Build in a container unless a call says otherwise (default: false; see Builds in a container)
  containerEngine?: 'docker' | 'podman'; // The only engine to use (default: the first that can be used, Docker before Podman)
}
```

> The `APVM_CACHE_DIR` environment variable, when set, overrides `cacheDir`
> (and the default) for every `Apvm` instance in the process. It is read
> from `process.env` when `create()` / `ApvmCache.open()` is called — in a
> worker thread, from that worker's own `process.env` — and a relative
> directory is made absolute then, so neither a later env change nor
> `process.chdir()` moves an existing instance's cache. Handy in tests to
> isolate the cache from the real `~/.apvm/cache` — this package's own test
> suite uses it (see the repository root's [`__tests__/setup.ts`](../../__tests__/setup.ts)).
>
> Unlike `ApvmCache.open()`, `Apvm.create()` reads its config leniently (as
> napi does): an unknown key such as `cachedir` is ignored and
> `cacheDir: undefined` means the default — so `apvm.cache()` then maintains
> `~/.apvm/cache`. Check `apvm.cache().dir()` before a destructive call when
> the config comes from untrusted or hand-written input.

#### `BuildOptions`

```ts
interface BuildOptions {
  project: string;        // "backwpup", "wp-rocket", or "imagify" currently
  gitRef: string;         // Any git ref (see above)
  version?: string;       // BackWPup: defaults to 9.99.99 when omitted (ignored for release: refs); WP Rocket / Imagify: auto-detected from source, rewritten into it when given
  variants?: string[];    // e.g., ["free", "pro-en"]. No-Op for WP Rocket / Imagify (No variants)
  outputDir: string;      // Absolute path for artifacts to be stored after build
  noCache?: boolean;      // Bypass the artifact cache for this build (default false)
  approvedForkCommit?: string | null; // Approve this full commit SHA of a fork PR (see Build Methods); null = absent
  trustFork?: boolean | null;    // Approve a fork PR whatever its commit (default false); not with approvedForkCommit; null = absent
  repoPath?: string | null;      // Build from this local git repository (absolute path; never cached; see Build Methods); null = absent
  includeUncommitted?: boolean | null; // With repoPath: add its uncommitted changes (default false); true without repoPath = InvalidArg
  fromRepo?: string | null;      // Build from this other github.com repository, OWNER/REPO (never cached; not with repoPath or a release: gitRef; see Other GitHub repositories); null = absent
  license?: string | null;       // Name of a stored license to put into the zip, never its key (wp-rocket only; see Licenses); null = absent
  timeoutMs?: number | null;     // Limit of the whole build, a wait for an identical one included, whole milliseconds, 1 to 86400000 (default 3600000 = 1 h; see Time limits); null = default
  stepTimeoutMs?: number | null; // Limit of each step, same unit and range (default 1800000 = 30 min); null = default
  container?: boolean | null;    // Run the build commands in a throwaway container (see Builds in a container); null = absent: the instance's default
  containerEngine?: never;       // Not a build option: any value but null rejects with InvalidArg (set it on the instance, see ApvmConfig)
  signal?: AbortSignal | null;   // Cancels the build when it aborts (BuildCancelled; see Cancelling); null = absent
}
```

#### `WarmOptions`

Passed to [`warmCache()`](#apvmwarmcacheoptions-onprogress-promisejsbuildoutput). Deliberately smaller than `BuildOptions`: no `outputDir` (nothing is delivered) and no `noCache` (warming _is_ a cache operation).

```ts
interface WarmOptions {
  project: string;        // "backwpup", "wp-rocket", or "imagify" currently
  gitRef: string;         // Any git ref (see above)
  version?: string;       // BackWPup: defaults to 9.99.99 when omitted (ignored for release: refs); WP Rocket / Imagify: auto-detected from source, rewritten into it when given
  variants?: string[];    // e.g., ["free", "pro-en"]. No-Op for WP Rocket / Imagify (No variants)
  approvedForkCommit?: string | null; // As BuildOptions, but an untrusted fork PR warm rejects whatever they say (never cached)
  trustFork?: boolean | null;    // As BuildOptions (see approvedForkCommit)
  fromRepo?: never;              // Not a warm option: any value but null rejects with InvalidArg (never cached, nothing to warm); null is accepted at runtime only
  license?: never;               // Not a warm option either: a license goes only into a delivered zip
  timeoutMs?: number | null;     // As BuildOptions, the cache write included
  stepTimeoutMs?: number | null; // As BuildOptions; the cache write is a step too
  container?: boolean | null;    // As BuildOptions; only builds with the same choice are served from it
  containerEngine?: never;       // Not a warm option either, as in BuildOptions
  signal?: AbortSignal | null;   // As BuildOptions
}
```

#### `JsBuildOutput`

```ts
interface JsBuildOutput {
  result: JsBuildResult;        // Artifacts and version info
  resolvedRef: JsResolvedRef;   // Resolved git reference metadata
  commit: string;               // Full commit SHA
  commitShort: string;          // Short SHA (7 chars)
  branch: string;               // Checked-out branch name (`owner:branch` for a fork PR, as `resolvedRef.gitRef`)
  description: string;          // e.g., "PR #123 (branch: feature/x) @ a1b2c3d", "PR #1177 (fork: owner:develop) @ a219de9", "branch 'develop' @ e4f5g6h"; the name escaped and cut at 256 chars (`…`), `resolvedRef.gitRef` / `source.value` exact
  fromCache: boolean;           // true when every artifact came from the cache
  versionOverride?: JsVersionOverride; // set if the source version was rewritten
  local?: JsLocalOrigin;        // set for a repoPath build: { repoPath (the repository's root), uncommitted }
  fromRepo: string | null;      // a fromRepo build's canonical owner/repo (GitHub's name, not as typed); null otherwise
  license: string | null;       // name of the license in the zip, which then holds its key: do not share it; null without one
  container: { php: string | null; engine: 'docker' | 'podman' | null } | null; // the container it was built in; both null when all came from the cache; null for a build on this system
}
```

#### `JsBuildResult`

```ts
interface JsBuildResult {
  artifacts: JsProducedArtifact[];  // Built artifact files
  version: string;                  // Detected or provided version
}
```

#### `JsProducedArtifact`

```ts
interface JsProducedArtifact {
  variantId?: string; // Variant (e.g., "free", "pro-en"); undefined for single-output plugins
  path: string;       // Full path to the artifact file
  filename: string;   // File name only (e.g., "wp-rocket-3.17.4.zip")
  size: number;       // File size in bytes
  origin: string;     // "cache" | "built" | "downloaded"
}
```

#### `JsReleaseSelector`

String enum for selecting which GitHub Release to download. Used with [`downloadReleaseBySelector()`](#apvmdownloadreleasebyselectorproject-selector-outputdir-variants-onprogress-promisejsbuildoutput).

> All string enums (`JsBuildPhase`, `JsCleanTarget`, `JsOutputStream`, `JsReleaseSelector`) are runtime enums, so members such as `JsReleaseSelector.Latest` work under TypeScript's `isolatedModules`. Their members are plain enumerable properties, like a compiled TypeScript enum, so `Object.values(JsReleaseSelector)` lists every value in declaration order.

```ts
export declare enum JsReleaseSelector {
  /** Latest non-prerelease, non-draft release (`releases/latest` endpoint). */
  LatestStable    = 'LatestStable',
  /** Second non-prerelease, non-draft release. */
  PreviousStable  = 'PreviousStable',
  /** Very latest non-draft release, including prereleases. */
  Latest          = 'Latest',
  /** Second non-draft release. */
  PreviousLatest  = 'PreviousLatest',
}
```

| Value              | GitHub API                                                                 |
|--------------------|----------------------------------------------------------------------------|
| `LatestStable`     | [`GET /releases/latest`](https://docs.github.com/en/rest/releases/releases#get-the-latest-release) |
| `PreviousStable`   | [`GET /releases`](https://docs.github.com/en/rest/releases/releases#list-releases) — second non-prerelease, non-draft |
| `Latest`           | [`GET /releases`](https://docs.github.com/en/rest/releases/releases#list-releases) — first non-draft |
| `PreviousLatest`   | [`GET /releases`](https://docs.github.com/en/rest/releases/releases#list-releases) — second non-draft |

#### Cache maintenance types

```ts
interface CleanOptions  { olderThan?: string; project?: string; dryRun?: boolean; target?: JsCleanTarget }
interface GcOptions     { checksum?: boolean } // also re-hash files (slowest)
interface VerifyOptions { checksum?: boolean }
declare enum JsCleanTarget { All = 'All', Builds = 'Builds', Releases = 'Releases' }
```

`olderThan` is an amount plus a unit: `m` minutes, `h` hours, `d` days, `w` weeks (`30d`, `12h`) — the CLI's `--older-than` grammar. Pass a member, e.g. `JsCleanTarget.Builds`.

Byte sizes and counts are `number`s; timestamps are ISO-8601 strings; fields that do not apply are absent.

| Type | Fields |
|---|---|
| `JsCacheUsage` | `cacheDir`, `exists`, `totalBytes`, `buildsBytes`, `releasesBytes`, `buildCount`, `releaseCount`, `fileCount`, `databaseBytes`, `oldestBuild?` / `newestBuild?` (when the oldest / newest build was *built* — `olderThan` goes by last use), `projects[]` (`project`, `buildCount`, `releaseCount`, `buildsBytes`, `releasesBytes`) |
| `JsCleanReport` | `buildsDeleted`, `releasesDeleted`, `bytesFreed`, `dryRun`, `failures: string[]` (directories that could not be removed; each line says whether `gc()` retries it or it must be removed by hand) |
| `JsGcReport` | `staleBuildRows`, `staleReleaseRows`, `orphanDirsRemoved`, `orphanBytesRemoved`, `staleTempFilesRemoved`, `damagedArtifacts`, `damagedBytesRemoved`, `failures: string[]` |
| `JsVerifyIssue` | `project`, `kind` (`'build'` → `version`, `commit`; `'release'` → `tag`), `filename`, `path`, `problem` (`'missing'`; `'size_mismatch'` → `expectedSize`, `actualSize`; `'checksum_mismatch'` → `expectedSha256`, `actualSha256`; `'unreadable'` → `details`, kept by `gc()`; `'invalid_record'` → `details`, removed by `gc()`) |
| `JsRepairReport` | `quarantinedDatabase?` (where the damaged database was kept), `rebuiltMissingDatabase` (it was missing or blank), `buildsAdopted`, `artifactsAdopted`, `entriesSkipped`, `orphanReleaseDirs` |
| `JsCacheStatus` | `state` (`'active'` \| `'disabled'` \| `'corrupted'` \| `'unavailable'`), `reason?` |

#### `JsBuildEvent` (Progress)

Events use a [discriminated union](https://www.typescriptlang.org/docs/handbook/2/narrowing.html#discriminated-unions) pattern:

```ts
interface JsBuildEvent {
  type: string;               // Event discriminator
  phase?: JsBuildPhase;       // For phase_started / phase_completed
  message?: string;           // For phase_started / warning
  step?: JsBuildStep;         // For step_started / step_completed
  stream?: JsOutputStream;    // For command_output ("stdout" | "stderr")
  line?: string;              // For command_output
  artifacts?: string[];       // For build_succeeded
  reason?: string;            // For build_failed
  resolvedRef?: JsResolvedRef; // For reference_resolved
  image?: JsImageCost;        // For container_image: { engine, download, peak, kept }, the last three in bytes
}
```

**Event types:**

| `type`               | Description                             | Key fields         |
|----------------------|-----------------------------------------|--------------------|
| `reference_resolved` | Input ref resolved to a concrete source | `resolvedRef`      |
| `phase_started`      | Build phase began                       | `phase`, `message` |
| `phase_completed`    | Build phase finished                    | `phase`            |
| `step_started`       | Individual step started                 | `step`             |
| `step_completed`     | Individual step finished                | `step`             |
| `command_output`     | stdout/stderr line                      | `stream`, `line`   |
| `warning`            | Non-fatal warning                       | `message`          |
| `container_image`    | The image of a [container](#builds-in-a-container) is made next, at this cost | `image` |
| `build_succeeded`    | Build completed successfully            | `artifacts`        |
| `build_failed`       | Build failed                            | `reason`           |

The `reference_resolved` event fires once, early — after the input ref is
resolved but before the clone/download — so consumers can display *what* is
being built (e.g. `event.resolvedRef.source.description` → `"branch 'develop'"`;
the name escaped and cut at 256 characters (`…`), `source.value` and
`resolvedRef.gitRef` exact).

**Build phases** (`JsBuildPhase`):

`Preflight` → `Cache` → `WaitForBuild` (only while [another call makes the same artifacts](#identical-builds); then `Cache` again, or on to `Clone`) → `ReleaseDownload` (if release) → `Clone` → `Checkout` → `DependencyCheck` → `PreBuild` → `Setup` → `Build` → `BuildHook` → `PostBuild` → `CollectArtifacts`

In a container, after `Checkout`: `PrepareContainer` → `Build` → `CollectArtifacts`.

### Error Handling

All errors from the Rust core are converted to JavaScript `Error` objects via N-API status codes:

| Rust Error                        | N-API Status      | When                              |
|-----------------------------------|-------------------|-----------------------------------|
| `ProjectNotFound`                 | `InvalidArg`      | Unknown project name              |
| `RepositoryNotFound`             | `InvalidArg`      | Repository path not found         |
| `PrivateRepoNoToken`             | `InvalidArg`      | Private repo without token        |
| `ForkNotApproved`, `ForkApprovalStale` | `InvalidArg` | Fork PR without an approval of its current commit; `err.code` is the variant's name, with the [retry properties](#build-methods) |
| `LocalRepo`                      | `InvalidArg`      | Unusable `repoPath` (not a directory, not a git work tree, bare, not the project's code, …) |
| `LocalRepoNotTrusted`            | `InvalidArg`      | Untrusted `repoPath` without an approval of its commit; `err.code` is the variant's name, with the [retry properties](#build-methods) |
| `LocalApprovalStale`             | `InvalidArg`      | `repoPath` build approved for another commit than `gitRef` resolves to now; `err.code` is the variant's name, with the [retry properties](#build-methods) |
| `SourceRepoNotFound`, `InvalidSourceRepo` | `InvalidArg` | Other GitHub repository to build from (`fromRepo`) missing (or hidden from the token), or unusable as asked |
| `SourceRepoNotTrusted`           | `InvalidArg`      | Other owner's GitHub repository without an approval of its commit; `err.code` is the variant's name, with `repo` and `commit` (`null` when unknown: only `trustFork` approves) |
| `SourceRepoApprovalStale`        | `InvalidArg`      | Other GitHub repository approved for another commit; `err.code` is the variant's name, with `repo`, `approved`, `current` |
| `ReleaseNotFound`                | `InvalidArg`      | No release for given tag          |
| `NoMatchingReleaseAssets`        | `InvalidArg`      | No matching variant assets        |
| `ReleasesNotAvailable`           | `InvalidArg`      | apvm downloads no releases of this plugin |
| `Config`                          | `InvalidArg`      | Invalid configuration             |
| `License`                        | `InvalidArg`; `GenericFailure` for a file that cannot be read | A [license](#licenses) that is not stored or not for the project, a stored key in another option beside it, or a refused license file; what was given is never repeated |
| `Storage`                        | `InvalidArg` for invalid input or a missing source file; `GenericFailure` otherwise | Artifact store errors |
| `Sites`                          | `InvalidArg` for `invalid_input` (but invalid builder plugin hints); `GenericFailure` otherwise | Site errors; `err.code` is the library's code in PascalCase (`SshUnreachable`, …), `InvalidArg` for bad input |
| `Deploy`                         | `InvalidArg` for the variant rules (`NotInstallable`, `VariantsRequired`, `UnknownVariant`, `DuplicateVariant`); `GenericFailure` otherwise | Build → install refusals; `err.code` is `InvalidArg`, or the library's code in PascalCase (`VariantConflict`, `PackageInvalid`, `ConfirmationRequired`) |
| `BuildTimedOut`                  | `GenericFailure`  | The build reached a [time limit](#time-limits); `err.code` is the variant's name, with `timeoutMs` and `step` (`null`: the whole build) |
| `GitHub`, `Git`, `RefNotFound`, `Build`, `Project`, `Io`, `Json` | `GenericFailure` | API, git (an unknown ref included), build, project, I/O or JSON errors |
| `Container`                      | `GenericFailure`  | The build cannot run [in a container](#builds-in-a-container), or did not end well there, or [`cleanContainers()`](#what-apvm-keeps-in-the-engine) has no engine; `err.code` is `ContainerUnavailable` or `ContainerFailed`, with `reason` and `engine` |
| `PlatformUnsupported`            | `GenericFailure`  | The plugin cannot be built on this platform (`installBuild()`: before any site is contacted); a release is downloaded all the same |
| `Cache`                          | `GenericFailure`  | `warmCache()` of an untrusted fork PR (such builds are never cached) |
| `Update`, `Uninstall`, `Skill`   | `GenericFailure`  | CLI-only, mapped for completeness |

A call aborted through its [`signal`](#cancelling) rejects with `err.code` `BuildCancelled`; no Rust error stands for it.

Errors are thrown as Promise rejections — they never crash the Node.js process. For the build methods, napi's own argument conversion is the exception: an argument of the wrong type, or an unknown enum value, throws synchronously. The cache maintenance methods read their arguments themselves and always reject, with their own codes (see [Cache Maintenance](#cache-maintenance)); so does `cleanContainers()`. `SiteInventory` is synchronous: it reads its arguments itself and throws, with its own codes (see [Site Inventory](#site-inventory)). `SiteManager`'s methods read their arguments themselves and always reject, also when reading an argument throws (a getter, a `Proxy` trap: `InvalidArg`, `an argument threw while it was read: …`); `classifyWp` throws the same (see [Site Manager](#site-manager)).

```ts
try {
  const output = await apvm.build({
    project: 'backwpup',
    gitRef: 'pr:999999',
    outputDir: '/tmp/output',
  });
} catch (err) {
  // err is a standard JavaScript Error
  console.error(err.message);
}
```

## Supported Projects

| Project     | Variants             | Version    | Releases |
|-------------|----------------------|------------|----------|
| `backwpup`  | free, pro-de, pro-en | Required   | Yes      |
| `wp-rocket` | (single)             | Optional   | No       |
| `imagify`   | (single)             | Optional   | No       |

## Full Example

```ts
import { Apvm } from 'apvm-napi';

async function main() {
  // Create with automatic token resolution
  const apvm = await Apvm.createWithTokenResolution();

  if (!apvm.hasToken()) {
    console.warn('No GitHub token found — private repos will fail');
  }

  console.log('Available projects:', apvm.listProjects());

  // Build with progress reporting
  const output = await apvm.build(
    {
      project: 'wp-rocket',
      gitRef: 'develop',
      outputDir: '/tmp/apvm-output',
    },
    (err, event) => {
      if (err || !event) return;
      switch (event.type) {
        case 'phase_started':
          console.log(`▶ [${event.phase}] ${event.message}`);
          break;
        case 'step_started':
          console.log(`  ▷ ${event.step?.label}`);
          break;
        case 'build_succeeded':
          console.log(`✔ Build succeeded: ${event.artifacts?.length} artifacts`);
          break;
        case 'build_failed':
          console.error(`✘ Build failed: ${event.reason}`);
          break;
      }
    },
  );

  console.log(`Built: ${output.description}`);
  console.log(`Version: ${output.result.version}`);
  console.log(`Commit: ${output.commitShort}`);

  for (const artifact of output.result.artifacts) {
    console.log(`  ${artifact.filename} (${artifact.size} bytes, sha256: ${artifact.sha256})`);
  }
}

main().catch(console.error);
```

## Architecture

```
┌────────────────┐     ┌──────────────┐     ┌──────────────┐
│  JS Consumer   │────▶│   JsApvm     │────▶│  apvm_core   │
│  (TypeScript)  │     │  (N-API)     │     │   ::Apvm     │
└────────────────┘     └──────────────┘     └──────────────┘
      Promises            bridges              Rust async
```

- **`apvm.rs`** — Main `Apvm` class exposed to JS. Wraps `apvm_core::Apvm` in `Arc` for safe concurrent access.
- **`config.rs`** — `ApvmConfig` JS object mapped to `apvm_config::Config`.
- **`container.rs`** — Builds in a container: an instance's defaults, where a call's build runs, and their JS types. **`container_upkeep.rs`** — `containerStatus()` and `cleanContainers()`: views of `apvm_core::container::upkeep`.
- **`types.rs`** — All JS-compatible types: `JsBuildOutput`, `JsBuildEvent`, `JsBuildPhase`, etc.
- **`progress.rs`** — Bridges `ProgressReporter` trait to a JS callback via `ThreadsafeFunction`.
- **`abort.rs`** — Cancels a call when its `AbortSignal` aborts: adds the listener, and removes it before the promise settles.
- **`error.rs`** — Converts `apvm_core::Error` to `napi::Error` with appropriate status codes.
- **`sites_inventory.rs`** — `SiteInventory`, over `apvm_sites::inventory::io` (tracked loads, guarded saves, locked updates).
- **`sites_types.rs`** / **`sites_input.rs`** — The inventory's JS records, and the strict reading of JS arguments into them.
- **`sites.rs`** — `SiteManager`, over `apvm_sites::SiteManager` (probe, list, status, plan, apply, run); **`sites_query.rs`** / **`sites_lifecycle.rs`** / **`sites_install.rs`** its arguments (`install`'s options and its `JsPackage`; zips inspected by `apvm_sites::ops::staging::inspect_all`, as the CLI's), **`sites_report.rs`** / **`sites_lifecycle_report.rs`** its reports (lifecycle words and kinds from `apvm_sites::ops::words`), **`sites_progress.rs`** its events (`ThreadsafeFunction`); **`sites_run.rs`** / **`sites_run_report.rs`** `runWp`'s and `classifyWp`'s arguments and report (`JsNote` shared with the lifecycle reports); **`sites_install_build.rs`** `apvm.installBuild()` (core's `deploy`: `declared_packages`, `build_package`, `BuiltPackages::bind_gated`).

## Dependencies

| Crate                                        | Version   | Purpose                           |
|----------------------------------------------|-----------|-----------------------------------|
| [napi](https://docs.rs/napi/3)              | 3         | N-API bindings (async, napi8)     |
| [napi-derive](https://docs.rs/napi-derive/3)| 3         | Proc macros for `#[napi]`         |
| [napi-build](https://docs.rs/napi-build/2)  | 2         | Build script for `.node` output   |
| [tokio](https://docs.rs/tokio/1)            | 1         | Async runtime (multi-thread)      |
| [apvm-core](../core/README.md)              | workspace | Core build and git logic          |
| [apvm-config](../config/)                    | workspace | Configuration types               |
| [apvm-storage](../storage/)                  | workspace | Artifact storage                  |
| [apvm-sites](../sites/README.md)            | workspace | Site inventory and remote sites   |

## Building

```sh
# Release build (from repo root)
npm run build

# Debug build
npm run build:debug
```

## Running Tests

```sh
npm test
```

Tests use [Vitest](https://vitest.dev/) and cover instance creation, token methods, project listing, build error handling, a full end-to-end build of WP Rocket, time limits, cancelling (`abort.test.ts`), licenses (`license.test.ts`), builds in a container and what they leave in the engine (`container.test.ts`, with a fake engine: no test reaches a real one), the cache, and the sites surface (`sites*.test.ts`: inventory, probe/list/status, lifecycle, install, `installBuild`, multisite, `runWp`) against hermetic fake sites ([`__tests__/sites-lab.ts`](../../__tests__/sites-lab.ts), at the repository root). [`__tests__/setup.ts`](../../__tests__/setup.ts) points `APVM_CACHE_DIR`, `APVM_INVENTORY` and `APVM_LICENSES` at temp paths for every file. Rust unit tests: `cargo test -p apvm-napi`.

For full TypeScript type definitions, see [`index.d.ts`](../../index.d.ts) in the repository root.
