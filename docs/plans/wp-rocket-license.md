# WP Rocket license in the delivered zip

Status: **planned** for **3.8.0** ([issue #1](https://github.com/wp-media/automation-plugin-version-manager/issues/1)). Paths are under `crates/` unless they start with `.claude/`, `docs/` or `__tests__/`. Checked against 3.7.0 (`0217254`) and wp-media/wp-rocket `540f2471` (2026-12-24). Keys and emails here are fake.

## TL;DR

- **Store once:** `apvm license add normal --email qa@example.test` asks for the key without showing it (scripts: `--key-stdin`). Also `license list` and `license remove`. File: `~/.apvm/licenses.json`, private (`0600`).
- **Use by name:** `apvm build wp-rocket pr:12 ./out --license normal`, and the same option on `apvm wp install`. Without it, everything stays as today.
- **How:** WP Rocket is built and cached without a license, in a private folder. Only the copy handed to you gets the key, in a new zip `wp-rocket-<version>-licensed.zip` (`0600`). The part of apvm that builds and caches never receives the key.
- **The key is never printed**, not even masked, and never accepted as an argument.
- Core and Node.js get the same: `BuildRequest::license`, `license: 'normal'` or `{ email, key }`.
- Nine small phases, then the release. One new direct dependency, `console`, which is already in `Cargo.lock`.

## 1. What was checked

### WP Rocket (public repository, read only)

| Fact | Where |
|---|---|
| The file is `licence-data.php` (British spelling) in the plugin's root folder; `wp-rocket.php` includes it when readable, before the rest of the plugin | `wp-rocket.php:93-94` |
| The source **already ships it with empty values**. Same blob (`bcd7ffaf`) in v3.5, v3.17.3, v3.17.4, v3.23.5 and `540f2471`; an older form in v3.0. Every zip apvm builds therefore already has one: it must be **replaced**, not added | `licence-data.php` |
| Not excluded from the zip, by `.gitattributes` or by apvm | `core/src/build/plugins/wpr.rs` (`ZIP_EXCLUSIONS`, two tests name the file) |
| Constants already defined (`wp-config.php`) win: the file defines only what is missing | `licence-data.php` |
| The constants win over the options saved in the database | `inc/classes/admin/class-options-data.php:64-67` |
| A key is valid only with **exactly 8 characters** | `inc/functions/options.php:436` |
| On the first admin page after an install or a version change, WP Rocket checks the key with its server; if valid it saves it and **deletes the file** (not on multisite). Reinstalling the same version does not trigger this | `inc/admin/upgrader.php:33`, `inc/functions/options.php:457-614` |

### apvm: the design holds

| Question | Answer, in the code |
|---|---|
| Can the delivered copy differ from the cached one? | Yes, since 3.7.0. The cache write reads private copies (`FilesToStore::of_workspace`, `save_download`) or files already in the cache, **never the output directory** (`core/src/commands/cache.rs`, "Detached work") |
| Do all sources pass one point? | Yes: `BuildCommand::produce` (`core/src/commands/build.rs`) serves cache hits, partial reuse, clones, releases, `--from-repo`, forks and `--repo`. `wp install` and napi get there through `Apvm::build` |
| Cache hits, waiting for identical builds? | Unchanged. The cache key, the locks and the stored file know nothing of a license; two builds that differ only in the license share one build |
| Can the zip be rewritten without unpacking it? | Yes: `ZipWriter::raw_copy_file` of `zip` 9.9.0 (the locked version). **Tried:** a 3009-entry zip made by `zip`, rewritten without one entry and with a new one: 15 ms (release build), contents, modes, times and names (UTF-8 too) equal after `unzip`, `unzip -t` clean, PHP's `ZipArchive` with `CHECKCONS` opens it |
| Time limit and cancel? | Nothing may be awaited after the first file is delivered (`produce`'s contract, `delivery_tests.rs`). So the rewrite runs without an await, like today's copies. Dropping a build before it leaves nothing |
| Rejected zips? | `apvm_sites::PluginPackage::inspect` already refuses damaged, ambiguous or duplicated entries, zip bombs and more than one root folder |

**Two traps found:** `BuildOutput::to_source_artifacts()` lets a library caller store delivered files in a cache of its own (D9), and `BuildSucceeded` would report paths of the private folder (P3).

### Alternatives, not taken

| Alternative | Why not |
|---|---|
| Write the file into the checkout before building | The key reaches composer, build scripts and fork code; it would need `--no-cache` and its own cache rules |
| Deliver as today, then edit the zip in the output directory | The unlicensed zip exists there for a moment, and stays if the edit fails: easy to mistake for the licensed one |
| Only document `wp-config.php` constants | Works today, but is not what the issue asks for |

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | **Commands:** `apvm license add <NAME> [--email <EMAIL>] [--key-stdin] [--replace]`, `license list`, `license remove <NAME> [-y]`. No `show`: `list` already shows all that may be shown (name, email, file) | Smallest set. The word is "license" everywhere except in WP Rocket's file name |
| D2 | **Name:** 1 to 64 of `a-z 0-9 . _ -`, starting with a letter or digit | As inventory ids |
| D3 | **Key:** exactly 8 of `A-Z a-z 0-9`. **Email:** at most 254 characters; one `@`; before it 1 to 64 of `A-Za-z0-9._%+-`; after it at least two labels of `A-Za-z0-9-` separated by dots, none empty, none starting or ending with `-`. Surrounding spaces are trimmed | None of these characters is special in PHP. An address with `'` is refused with a clear message. The 8 is WP Rocket's own rule and catches wrong pastes |
| D4 | **PHP:** the values are still written through an escaping function (`\` and `'`) | Second barrier if D3 is ever relaxed |
| D5 | **Asking for the key:** on a terminal, a prompt that shows nothing. With `--key-stdin`, one line from a pipe. Neither: refused, naming `--key-stdin`. There is no `--key` | An argument ends up in the shell history and in `ps`. `config set token` does take one; that is not copied |
| D6 | **Prompt library:** `console` 0.16, `default-features = false, features = ["std"]`. `Term::read_secure_line` tried on Linux with a pseudo-terminal: shows nothing | `std` cannot do it, `rustix` only on Unix, and apvm runs on Windows. `indicatif` already brings this crate, in this version |
| D7 | **Storage:** `~/.apvm/licenses.json`, or the path in `APVM_LICENSES`. Details in P2A. A file others can read, a symbolic link or a broken file is **refused**, never repaired silently | A secret. Refusing links also avoids a key landing in a dotfiles repository |
| D8 | **Only `wp-rocket`** accepts a license; others are refused before any network access. **Every source works**, with `--no-cache` too. `--license` with `--warm-cache` is refused (nothing is delivered). A `licence-data.php` in the zip is always replaced; if the zip has none, one is added | |
| D9 | `to_source_artifacts()` and `to_source_artifacts_filtered()` return **nothing** for a licensed output | "Never cached" also for library callers |
| D10 | **File name `…-licensed.zip`, mode `0600`** (Unix). Inside the zip: `0644`, the time of the entry it replaces (else the zip default), placed last | You see from the name that it holds a key, and a build without a license cannot overwrite it or be mistaken for it. WordPress uses the folder in the zip, not its name |
| D11 | **Fork PRs, `--repo` and `--from-repo` of others:** allowed once approved, as any build. No new question | Refusing would protect nothing: approved code runs as you and can already read the file (§3) |
| D12 | **What results show:** the license's name. `apvm build` also warns not to share the zip. Email only in `apvm license` output | |
| D13 | **`apvm uninstall`** keeps `~/.apvm`, licenses included, as it keeps the token. Its text does not change | Removing the last license deletes `licenses.json` |
| D14 | **Library:** the caller gives a `License` value; the core reads no default path. napi accepts a stored name or the values | Same rule as config and inventory |

## 3. Security: what this protects, and what not

**Protected:** the cache, build scripts, npm and composer (the key is not in the environment, the workspace or any argument), shell history, `ps`, text, `--json`, `--verbose`, `RUST_LOG` output, run logs, errors and Rust `Debug`.

**Not protected, on purpose:**

- Any program running as you can read `licenses.json`, **including approved fork code and the npm/composer scripts of any build**. File modes separate users, not programs. An encrypted file would need its own secret; the system keychain would need a large dependency and does not work on servers and CI.
- Whoever has the zip has the key. So do the administrators of the sites it is installed on, until WP Rocket deletes the file (§1).
- A key of 8 characters can be guessed from the zip's SHA-256 by someone who has the email and the same build. The CLI does not print that hash; napi's `installBuild()` report does (`packages[].sha256`), and a run log does if you install the licensed zip later with `--zip`. Documented.
- Windows has no `0600`: the file is as private as your profile folder, like `config.json` with the token.
- The key stays in memory until apvm exits; no wiping.

**Leftovers after a kill or Ctrl-C** (all readable only by you): `.apvm-licensed-*.tmp` in the output directory (a window of milliseconds, the key goes in last); the private `apvm-deploy-*` folder of `wp install`, removed by a later install after 24 h; the staging folder on the site, the same. These are today's rules (`deploy/private_dir.rs`, `sites/src/remote/staging.rs`).

## 4. Phases

| Phase | Depends on | Parallel with | Effort | Difficulty |
|---|---|---|---|---|
| P1 core: `License` and the PHP file | – | – | S | low |
| P2A core: the store | P1 | P2B | S | medium |
| P2B core: put a license into a zip | P1 | P2A | S | medium |
| P3 core: licensed builds | P2B | P2A, P4A | M | high |
| P4A CLI: `apvm license` | P2A | P3 | M | medium |
| P4B CLI: `apvm build --license` | P3, P4A (and [install-build-limits](install-build-limits.md) merged) | P5A | S | low |
| P5A core: licensed installs | P3 | P4B | XS | low |
| P5B CLI: `apvm wp install --license` | P4B, P5A | P6 | S | low |
| P6 napi | P2A, P5A | P5B | S | medium |
| P7 release | all | – | XS | low |

**Stack:** as it is (Rust edition 2024, `zip` 9.9.0, `clap` 4, `serde_json`, `tempfile`, napi 3, vitest 5) plus `console` 0.16 as a direct dependency (P4A).

**Every phase:** the validation of `AGENTS.md`; docs in the same change, as listed; `APVM_CACHE_DIR`, `APVM_INVENTORY` and, from P2A on, `APVM_LICENSES` set to throwaway paths; only fake keys (`fakekey1`) and `example.test` addresses. Every function documented and tested.

### P1 — Core: `License` and the PHP file

**Goal:** a validated license whose key cannot be printed by accident, and WP Rocket's file made from it.

**New `core/src/license.rs`** (`pub mod license` in `lib.rs`; re-export `License`, `LicenseError`):

```rust
/// Private fields; Clone, PartialEq, Eq. Debug is written by hand: key: "***".
pub struct License { name: String, email: String, key: String }

impl License {
    pub fn new(name: &str, email: &str, key: &str) -> Result<Self, LicenseError>; // trims, then D2, D3
    pub fn name(&self) -> &str;
    pub fn email(&self) -> &str;
    /// The secret itself: only for what must hold it. Never log or print it.
    pub fn expose_key(&self) -> &str;
}

/// A file a license adds to a plugin. Debug hides `content`.
pub struct LicenseFile { pub name: &'static str, pub content: String }
```

`LicenseError` (`thiserror`, `#[non_exhaustive]`), with these messages. The first three **never repeat the value**: it may be a key typed in the wrong place.

| Variant | Message |
|---|---|
| `InvalidName` | `invalid license name: use 1 to 64 lowercase letters, digits, '.', '_' or '-', starting with a letter or digit` |
| `InvalidEmail` | `invalid license email: use a plain address such as name@example.com` |
| `InvalidKey` | `invalid license key: a WP Rocket key has exactly 8 letters and digits` |
| `NotSupported { project }` | `'{project}' takes no license: only wp-rocket does` |

No `Display` and no `Serialize` on `License`.

**`core/src/build/plugins/mod.rs`:** new `Builder` method, default `None`:

```rust
/// The file that carries `license`, for the plugin's root folder in the zip.
/// `None` (default): the plugin takes no license.
fn license_file(&self, _license: &License) -> Option<LicenseFile> { None }
```

**`core/src/build/plugins/wpr.rs`:** implement it: name `licence-data.php`, content = the current upstream file, byte for byte, with the two values filled in through `php_quoted(value: &str) -> String` (single quotes; `\` → `\\`, then `'` → `\'`).

**`core/src/projects/registry.rs`:** `ProjectRegistry::license_file(&self, project: &str, license: &License) -> Result<LicenseFile>`: `ProjectNotFound`, or `NotSupported`. The one check used by every front end.

**Errors:** `Error::License(#[from] LicenseError)`, `#[error("{0}")]`, in `core/src/error.rs`; `deploy::error_code` → `invalid_input`; `napi/src/error.rs`, `core_error_status` → `InvalidArg` (its `match` is exhaustive, so this belongs here).

**Tests:** each rule at its limits (names of 0/1/64/65 characters; keys of 7/8/9; emails of 254/255, two `@`, no dot, `a..b@x.yz` accepted, non-ASCII refused). Hostile values refused for every field: `a');system('id');//`, `\`, `'`, `"`, `$x`, `<?php`, `?>`, newline, CR, NUL, a right-to-left mark, full-width letters. `php_quoted` on its own with the same values. The generated file against a golden string. `{:?}` of `License`, `LicenseFile` and of each error holds no key. Only `wp-rocket` returns a file. **PHP** (when `php` is installed, else a message and return, as the `zip` test in `wpr.rs` does): `php -l` accepts it; included with `ABSPATH` defined, the constants have the values; an already defined constant wins; without `ABSPATH` nothing is printed; `php_quoted` of every hostile value evaluates to exactly that value.

**Docs:** `core/README.md` (Plugin Builders, Error Handling).

**Done when:** nothing visible has changed and the validation passes.

### P2A — Core: the store

**Goal:** licenses kept safely in one file.

**New `core/src/license/store.rs`:**

```rust
pub const LICENSES_ENV: &str = "APVM_LICENSES";
pub const LICENSES_FILE_NAME: &str = "licenses.json";
pub fn env_override() -> Option<PathBuf>;           // unset or empty: None

pub struct LicenseStore { path: PathBuf }
impl LicenseStore {
    pub fn new(path: impl Into<PathBuf>) -> Self;
    pub fn path(&self) -> &Path;
    pub fn list(&self) -> Result<Vec<License>>;     // sorted by name; missing file: empty
    pub fn get(&self, name: &str) -> Result<License>;
    pub fn add(&self, license: License, replace: bool) -> Result<bool>; // true: replaced one
    pub fn remove(&self, name: &str) -> Result<License>;
}
```

File: `{"version": 1, "licenses": [{"name": "normal", "email": "qa@example.test", "key": "fakekey1"}]}`, through private serde structs with `deny_unknown_fields` (the only place that serializes a key). Read `version` first, so a newer file is recognized before its unknown fields fail.

- **Read:** `symlink_metadata`: missing → empty; link or not a regular file → refused. Open; on the open file check the mode (Unix: any bit of `0o077` → refused) and the size (at most 1 MiB). A leading BOM is accepted. Every entry goes through `License::new`; names must be unique. Reads take no lock: a save is one rename.
- **Write (`add`, `remove`):** create the folder if missing (`config_io::ensure_parent`, made `pub(crate)`; its error text names the folder); take an exclusive `File::lock` on `<file>.lock` (created `0600`, a link refused, never deleted); load; change; write a `tempfile` in the same folder (`0600` from the start); **check that its mode really is private before writing the key**, else refuse; `ensure_same_owner` (reuse from `config_io`, so `sudo apvm` cannot lock you out); write; sync (`tolerate_no_sync`); rename. A failure leaves the old file whole. The lock is never held while a user is asked something.
- Removing the last license deletes the file.

New `LicenseError` variants, all `invalid_input` except `Io` (→ the command's own code, `build_failed` in a build; give `LicenseError` a `code()` as `DeployError` has, and let napi map `Io` to `GenericFailure`):

| Variant | Message |
|---|---|
| `NotFound { name, known }` | `no license named '{name}' (stored: {known})`, or `(none is stored; add one with 'apvm license add')`. The name through `printable_clipped` |
| `Exists { name }` | `a license named '{name}' exists already` |
| `File { path, reason }` | `license file '{path}' {reason}` |
| `Io { path, source }` | `license file '{path}': {source}` |

Reasons: `is a symbolic link, which apvm does not follow` · `is not a regular file` · `can be read by other users (mode 0644): run chmod 600 on it` · `is larger than 1 MiB` · `was written by a newer apvm (version 2): update apvm` · `is not valid (line 3, column 14): fix it, or delete it and add the licenses again` · `is not valid (licenses[1].key): …` · `cannot be made private on this file system`. **Never pass on serde's message:** it quotes values, a key included.

**Tests** (temp folders): round trip; missing and empty file; replace; duplicate; remove, last one; names listed in order. Mode `0600` after each write, and under umask 0; modes `0644`, `0640`, `0604` refused. Link, dangling link, directory, FIFO (must not hang), link as lock file. Each broken file: its message holds no part of the key (also for a key in the wrong field, a wrong type, an unknown field, UTF-16). Newer version. Eight threads and two processes adding different licenses: all are there. A failed rename (folder in its place) keeps the old file and no temp file. `env_override` unset, empty, set (pure helper, as in the inventory).

**Docs:** `core/README.md` (new section "Licenses").

**Done when:** the store works from Rust; no front end uses it yet.

### P2B — Core: put a license into a zip

**Goal:** from a zip and a `LicenseFile`, a new complete zip in a target folder, or nothing.

**New `core/src/license/embed.rs`** (`pub(crate)`), two steps, so that several zips are all ready before the first appears:

```rust
/// A finished licensed zip under a temporary name; removed when dropped.
pub(crate) struct LicensedZip { temp: NamedTempFile, target: PathBuf, size: u64 }

pub(crate) fn prepare(source: &Path, root: &str, file: &LicenseFile, target: PathBuf) -> Result<LicensedZip>;
impl LicensedZip { pub(crate) fn put_in_place(self) -> Result<PathBuf>; }
pub(crate) fn licensed_name(filename: &str) -> String; // a.zip → a-licensed.zip
```

`prepare`: `NamedTempFile` in the target's folder, prefix `.apvm-licensed-`, suffix `.tmp` (mode `0600`); open `source` with `ZipArchive`; copy the comment (`set_raw_comment`); for each index `by_index_raw` + `raw_copy_file`, except the entry whose `name_raw()` is `<root>/<file.name>` (keep its `last_modified()`); then `start_file` with `Deflated`, `0644` and that time, write the content; `finish`; `sync_all`; read the size. `put_in_place`: `persist` (atomic, replaces an existing file). Errors: `Error::Build` through `fs::naming`, naming the target and never the temporary file.

`source` was inspected by the caller (P3), so names are unique and there is one root folder.

**Tests:** entries, bytes, modes, times and comment equal except the one entry; replaced (exactly once, last, `0644`, time kept) and added when missing; a zip made by this crate's `create_zip_archive` and one made by the `zip` program (when installed); stored and deflated entries, directories, UTF-8 and old-code-page names; the result passes `PluginPackage::inspect`; two runs give the same bytes; an existing target (also a symbolic link: the link is replaced, its target untouched); a folder in its place, a missing output folder and a truncated source leave no `.apvm-licensed-*`; dropping a `LicensedZip` removes it; mode `0600` under umask 0.

**Done when:** both functions are proven; nothing calls them.

### P3 — Core: licensed builds

**Goal:** `BuildRequest::license` works for every source, and the build and cache code cannot see the key.

**`core/src/commands/build.rs`:**

1. `BuildRequest`: `pub license: Option<License>` (default `None`, `Debug` stays safe through P1), setter `license(Option<License>)`; `into_build_request` sets `None`. `WarmRequest` gets no such field.
2. `BuildOutput`: `pub license: Option<String>`: the license's name; `None` at every existing constructor.
3. Rename today's `produce` to `produce_plain`. The new `produce`:

```rust
pub(crate) async fn produce(&self, mut request: BuildRequest, reporter: &dyn ProgressReporter,
                            warm_cache: bool) -> Result<Produced> {
    // Taken out: nothing below ever sees it.
    let Some(license) = request.license.take() else {
        return self.produce_plain(request, reporter, warm_cache).await;
    };
    licensed::refuse_warm(warm_cache)?;
    let file = self.registry.license_file(&request.project, &license)?; // before any work
    let hints = self.registry.plugin_hints()?;
    let stage = licensed::Stage::replacing(&mut request.output_dir)?;
    let held = licensed::HoldSuccess::new(reporter);
    let mut produced = self.produce_plain(request, &held, warm_cache).await?;
    stage.deliver(&mut produced.output, &license, &file, &hints, reporter).await?;
    Ok(produced)
}
```

**New `core/src/commands/licensed.rs`:**

- `Stage`: a temporary folder (`apvm-license-`, `0700` set at creation as in `private_dir.rs`) and the real output directory. It only ever holds unlicensed zips.
- `HoldSuccess`: a `ProgressReporter` that passes every event on but `BuildSucceeded`, whose paths are the stage's.
- `Stage::deliver`: (a) `apvm_sites::ops::staging::inspect` each staged zip (the last await; a refusal names the file, not the temporary folder); (b) then **without any await**: `create_output_dir`, `embed::prepare` all, `put_in_place` all; (c) set `output.license`, `result.build_dir` and each artifact's `path`, `filename`, `size` (`origin` stays: `cache`, `built` or `downloaded` is still true); (d) report `StepCompleted` with the label `Added license '<name>'` (command text: `licence-data.php`), then `BuildSucceeded` with the final paths. The root folder comes from `package.slug()`.
- `refuse_warm`: `Error::Cache`, as `local_build::refuse_warm` (kept total; no request can ask for it).

4. `to_source_artifacts*`: empty when `license` is set; say so in the docs (D9).

**Locks and cache write** stay in `Produced` and happen after delivery, as today. A build stopped at its limit between building and delivering loses its cache write too; accepted: a window of well under a second.

**CLI, only what the new field forces:** `cli/src/commands/build/json.rs`, `Built` gets `license: Option<String>` after `from_repo` (`null` without one); test literals of `BuildOutput` get `license: None`; regenerate the samples with a finished build; `references/json.md` names the field.

**Tests** (new `core/src/commands/build/license_tests.rs`, on `delivery_tests::Fixture` with a builder that makes a real plugin zip and accepts a license):

- For each of: fresh build, cache hit, partial reuse, `--no-cache`, release download, `--repo`, `--from-repo`, approved fork: the output has the key, `origin` is right, the output directory holds only `*-licensed.zip`.
- **The key is nowhere else:** walk the cache directory, the build's temp folders and all events; search raw bytes and every unpacked zip entry. The cached zip has the same SHA-256 as after a build without a license.
- Licensed, then plain, then with another license: one single build ran, three correct zips.
- A plain and a licensed build at the same time share one build (extend `turn_tests` style).
- Build limit and drop before delivery: no file in the output directory. `never_waits_after_delivery` for a licensed build.
- `imagify` and `backwpup` refused with nothing cloned; an unknown project keeps its own error.
- A zip that is no plugin package: error, nothing delivered. An output directory that is a file: error naming it.
- Exactly one `BuildSucceeded`, last, with existing paths.
- `to_source_artifacts` empty; `{:?}` of request and output without the key.

**Docs:** `core/README.md` (`BuildRequest`, `BuildOutput`, pipeline).

**Done when:** all of these pass and no existing test changed, except for the new field in struct literals and samples.

### P4A — CLI: `apvm license`

**Goal:** the three commands, in text and `--json`.

**Files:** new `cli/src/commands/license.rs` (arguments, `execute`, `reply`) and `license/{key.rs,json.rs,tests.rs}`; `commands/mod.rs`; `main.rs` (`Commands::License`, dispatched early like `config`: no GitHub client); `paths.rs` (`licenses_file(env_override)`, like `inventory_file`); `prompt.rs`; `usage.rs`; root and CLI `Cargo.toml` (`console`).

**Asking** (`prompt.rs`): `hidden_line(prompt) -> io::Result<Option<String>>`: `None` unless stdin **and** stderr are terminals; else write the prompt to stderr and `Term::stderr().read_secure_line()`. Check both first: `console` returns an empty string without a terminal. Order: check the name and that it may be written (exists without `--replace`), then email, then key; the store checks again under its lock.

- **Email:** `--email`, else asked (`License email: `, shown); no terminal: refused, naming `--email`.
- **Key:** terminal: `License key (not shown): `, whether or not `--key-stdin` is given. Pipe with `--key-stdin`: read at most 1 KiB; one line, its line end and surrounding spaces dropped; empty, a second non-empty line, or not UTF-8 → refused without quoting. Pipe without the flag: `the license key can't be asked for: stdin and stderr are not terminals; pass --key-stdin and pipe the key`. An empty answer at the prompt: `InvalidKey`.

**Texts:**

```text
$ apvm license add normal --email qa@example.test
License key (not shown):
Saved license 'normal' (qa@example.test).          # Replaced license 'normal' (…).
$ apvm license list
  NAME      EMAIL
  normal    qa@example.test

File: /home/u/.apvm/licenses.json
$ apvm license list                                # empty
No licenses stored. Add one: apvm license add <NAME>
$ apvm license remove normal
Remove license 'normal' (qa@example.test)? [y/N] y
Removed license 'normal'.
```

Refusal hint for `Exists`: `pass --replace to replace it`. Declined: as `group remove` (exit 0, `aborted`, `operation: "license remove"`). Not a terminal without `-y`: `confirmation_required`.

**JSON:** add `{license: {name, email}, replaced: bool}` · list `{file, licenses: [{name, email}]}` · remove `{removed: {name, email}}`. No field for the key, not even masked: the documents then need no rule about it. New fallback code `license_failed` (I/O). A symlinked or broken file is `invalid_input`; its messages are safe (P2A), so no `Redacted` is needed.

**`usage.rs`:** `apvm license add normal fakekey1` makes clap quote the key. Extend `names_config` (rename: `may_hold_secret`) to words starting with `license` or `licence`, so the document gives only the kind of error, as for `config`. `--license` starts with `-` and is not affected.

**Tests:** unit: each text and document, stdin rules, order of the questions, declined. `cli/tests/cli_license.rs` with the real binary: pseudo-terminal (`common::terminal`): the typed key does not appear on it, also with `--json`; `--key-stdin`; file mode; `APVM_LICENSES`; broken, readable and linked file; `RUST_LOG=trace` and `--verbose`: no key in any output. `cli_json/license.rs` with samples for each command (main, `replaced`, `empty`, `refused`, `aborted` where a terminal allows) and `private.rs`: no sample may hold the tests' fake key. `usage.rs` tests as for `config`. `cli_lifecycle.rs`: after `apvm uninstall` the file is still there.

**Docs:** `SKILL.md` (description, default paths, command section, `APVM_LICENSES`, errors), `references/json.md` (documents, code, `aborted` operations, the sentence on secrets outside `config`), `cli/README.md` (command, environment, default paths), root `README.md` (feature, environment), `AGENTS.md` (command list, flags, environment variables, cache isolation: `APVM_LICENSES`). No new skill file, so the `SKILL_FILES` lists stay.

**Done when:** a license can be added, listed and removed on all platforms' CI.

### P4B — CLI: `apvm build --license <NAME>`

**Goal:** the issue, from the command line.

- `cli/src/commands/build.rs`: `license: Option<String>` in `SourceArgs` (shared with `wp install`), `--license <NAME>`:

  > Put this stored WP Rocket license into the delivered zip (see `apvm license`)
  >
  > Only for wp-rocket. The zip is named `…-licensed.zip` and holds your key: do not share it. The build is cached without the license.

  Add `"license"` to `warm_cache`'s `conflicts_with_all`.
- `commands/license.rs`: `pub fn stored(name: &str, path: &Path) -> apvm_core::Result<License>`. `BuildArgs::run` calls it, then `registry.license_file(…)`, after the plugin is known and before `--repo` is opened and the header is printed. `execute` and `reply` get the licenses path from `main.rs`. The `Job` holds the `License`, so an approved retry uses the same one.
- Header: `  License: normal` after `Variants`. Summary (`build_summary`, shared): `  License: normal` after `Version`. Then, for `apvm build` only, a warning on stderr: `The zip holds the key of license 'normal': do not share it.` With `--json` it is a notice of kind `license_in_zip`.

**Tests:** arguments and conflicts; header, summary, warning and notice, present only with a license; unknown name (lists the known ones), unsupported plugin, unreadable file: refused with nothing built. JSON samples `build--license`, `build--license-unknown`, and `Built.license`. **E2E, `cli/tests/cli_license_build.rs`:** the real binary builds a small WP Rocket stand-in (`wp-rocket.php` with the include of §1, upstream's `licence-data.php`), reached as `https://github.com/wp-media/wp-rocket.git` through git's `insteadOf` as in `cli_json/build.rs`; a stand-in `composer`; real `rsync` and `zip` (skipped with a message where missing). Build with a license, again from the cache, without one. Then: PHP reads the right constants from the unpacked zip; the key is in no file under the home, the cache, `TMPDIR` or in any output, except `licenses.json` and the licensed zip (zips searched unpacked).

**Docs:** `SKILL.md` (build section, plugin table), `json.md` (field, notice), `cli/README.md`, root `README.md`, `AGENTS.md` flag list.

### P5A — Core: licensed installs

`core/src/deploy.rs`: `BuildPackageRequest::license: Option<License>` (`#[non_exhaustive]`, so compatible), setter, passed on in `build_request`; `log_line` ends ` license 'normal'` (through `log_quoted`), **after** the limits that the other plan appends; `Apvm::install_build` checks `registry.license_file` before any site is contacted; `error_code` as P1.

**Tests:** as those of `from_repo` in `deploy/tests.rs`: passed on, also after an approval; log line without the key or email and unchanged without a license; an unsupported project refused before the engine is asked; the packages point at `…-licensed.zip` and the folder is gone afterwards.

**Docs:** `core/README.md` (deploy section).

### P5B — CLI: `apvm wp install --license <NAME>`

- `wp/install.rs`: `mut_arg("license", …requires("plugin"))` with its own help (built only after the confirmation; the uploaded and temporary copies are removed). `prepared` reads the license and checks the plugin **before any site is reached**, also with `--dry-run`. The licenses path comes with `BuildContext`.
- `wp/install/build.rs`: `ApvmPackager::license(…)`; `source_text`: `(built after confirmation; cache used when possible; license normal)`; the summary line comes from P4B. No "do not share" warning: the file is temporary.
- `wp/install/json.rs`: `Source.license` (name or `null`); `Built.license` is there since P3.
- Say in the docs: constants in `wp-config.php` win; on multisite the file stays; same-version reinstall keeps it until WP Rocket's next check.

**Tests:** as those of `--from-repo` (`install/tests/from_repo.rs`): refused with `--zip` only; source line; run log; unknown license before any site; JSON samples `wp-install--dry-run` and `--build` with the field, and one with a license. `cli_remote.rs` (fake server): the uploaded zip has the key, no run log and no output has it, both temporary folders are gone. **Real WordPress** (`cli_wp_install_e2e.rs`, `APVM_E2E_SITES=1`): the stand-in of P4B installed and activated; `wp eval` prints the email and the key's length; `harness.sh reset` after.

**Docs:** `SKILL.md`, `references/sites.md`, `json.md`, `cli/README.md`, `AGENTS.md`.

### P6 — napi

- `BuildOptions.license` and `JsInstallBuildOptions.license`: `string | JsLicense | null`; `JsLicense { name?: string, email: string, key: string }` (`name` default `custom`). A string is looked up in `APVM_LICENSES` (from `process.env`, as `js_inventory_override` does), else `~/.apvm/licenses.json`.
- One shared reader in a new `napi/src/license.rs`, used by `build()` and `installBuild()` (`BUILD_KEYS`, `OriginFields`). `WarmOptions.license`: `ts_type = "never"`, refused like `fromRepo`. The positional helpers (`buildFromPr`, …) pass `None`.
- `JsBuildOutput.license: string | null`. Refused values reject with `InvalidArg` and never quote the key; `installBuild()` refuses before any site is reached.
- `InstallBuildCall`'s `Debug` stays safe through P1.

**Tests:** Rust: every form, `null`, wrong types, unknown keys in the object, `warmCache`. `__tests__/setup.ts`: `APVM_LICENSES` to a temp file. `__tests__/license.test.ts`: by name and by value; the zip's file; second build `fromCache: true` with another license; errors without the key (message, `stack`, properties); a worker's own `process.env`; progress events without the key. `contracts.test.ts` if it lists options.

**Docs:** `napi/README.md` (options, result, the `sha256` note of §3). Never commit `index.js`, `index.d.ts` or `*.node`.

### P7 — Release 3.8.0

Together with [install-build-limits](install-build-limits.md): version bump, `SKILL.md`'s version line, one pass over all docs against `apvm license --help`, `apvm build --help` and `apvm wp install --help`. Then trim this plan to what outlives the release, and close the issue (the user or the supervisor).

**Check by hand before the release:** the prompt on Windows and macOS; one real build of `wp-rocket` with a real license on a test site, by the user.

## 5. Shared with install-build-limits

Both change: `core/src/deploy.rs` and `deploy/tests.rs`, `core/README.md`; `cli/src/commands/build.rs`, `build/json.rs`, `wp/install.rs`, `wp/install/build.rs` and their tests; `napi/src/sites_install_build.rs` and tests, `napi/README.md`, `__tests__/sites-install-build.test.ts`; `cli/README.md`, `SKILL.md`, `references/sites.md`, `references/json.md`, `AGENTS.md`.

All are small additions side by side. **Merge install-build-limits before P4B.** P1, P2A, P2B and P4A touch none of its code files; P3 meets it only in `build/json.rs` and test literals.

## 6. Risks

| Risk | Mitigation |
|---|---|
| The key reaches the cache | It is taken out of the request before the build starts; P3's search through every stored file; `to_source_artifacts` (D9) |
| The key is printed by a later change | No `Display`/`Serialize`, safe `Debug`; the no-key searches in P4A, P4B, P5B and P6 cover text, JSON, logs and errors |
| Builds without a license change | `produce` hands them to the old code untouched; existing tests stay as they are |
| Rewriting damages a zip | Inspected before; P2B compares every entry; checked again by `wp install` and in the E2E tests |
| WP Rocket renames the file or changes the key's length | One constant, one rule; the build then still works, only the license is not picked up. Nothing in a build can detect this |
| Someone shares a licensed zip | Name, warning, `0600` |
| New public fields (`BuildRequest`, `BuildOutput`) break Rust callers that write them as literals | Same as `limits` and `from_repo` before; stated in the release notes |

## 7. Not verified

- WP Rocket's behavior is read from its source, not run; no real key was used. Only the key's **length** is certain; letters and digits only is taken from the issue's example.
- Whether reseller or RocketCDN accounts need anything beyond key and email. The source reads only these two from the file.
- The zip rewrite was tried on a made-up zip on Linux, not on a real WP Rocket build, nor on Windows or macOS.
- The hidden prompt on Windows and macOS. After Ctrl-C at the prompt the terminal may keep hiding input until the shell resets it (`console` restores it only when the prompt ends normally); `stty sane` repairs it.

## 8. Later, if wanted

`apvm license edit`/`show`; a default license; managing licenses from Node.js; licenses of other plugins (add an optional `plugin` field to the file); a random comment in `licence-data.php` against the SHA-256 guess of §3; the system keychain.

## 9. Open questions

None that block. Two decisions are easy to turn around if you disagree: the `-licensed` name (D10) and allowing approved foreign code (D11).
