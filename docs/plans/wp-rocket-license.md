# WP Rocket license in the delivered zip

Status: **planned** for **3.8.0** ([issue #1](https://github.com/wp-media/automation-plugin-version-manager/issues/1)). Paths are under `crates/` unless they start with `.claude/`, `docs/` or `__tests__/`. Checked against 3.7.0 (`0217254`) and wp-media/wp-rocket `540f2471` (2026-12-24). Keys and emails here are fake.

## TL;DR

- **Store once:** `apvm license add reseller --email qa@example.test` asks for the key without showing it (scripts: `--key-stdin`). `reseller` is a name you choose, to tell your licenses apart. Also `license list` and `license remove`. File: `~/.apvm/licenses.json`, private (`0600`).
- **Use by name:** `apvm build wp-rocket pr:12 ./out --license reseller`, and the same option on `apvm wp install` and in Node.js (`license: 'reseller'`). Without it, everything stays as today.
- **How:** WP Rocket is built and cached without a license, in a private folder. Only the copy handed to you gets the key, in a new zip `wp-rocket-<version>-licensed-<name>.zip` (`0600`). The part of apvm that builds and caches never receives the key.
- **The key is never printed**, not even masked, and never accepted as an argument.
- **A licensed zip lying in a clone** is left out of later `--repo … --uncommitted` builds, with a warning.
- Eleven small phases, then the release. One new direct dependency, `console`, which is already in `Cargo.lock`.

## 1. What was checked

### WP Rocket (public repository, read only)

| Fact | Where |
|---|---|
| The file is `licence-data.php` (British spelling) in the plugin's root folder; `wp-rocket.php` includes it when readable, before the rest of the plugin | `wp-rocket.php:93-94` |
| The source **already ships it with empty values**. Same blob (`bcd7ffaf`) in v3.5, v3.17.3, v3.17.4, v3.23.5 and `540f2471`; an older form in v3.0. Every zip apvm builds therefore already has one: it must be **replaced**, not added | `licence-data.php` |
| Not excluded from the zip, by `.gitattributes` or by apvm | `core/src/build/plugins/wpr.rs` (`ZIP_EXCLUSIONS`, two tests name the file) |
| Constants already defined (`wp-config.php`) win: the file defines only what is missing | `licence-data.php` |
| The constants win over the options saved in the database | `inc/classes/admin/class-options-data.php:64-67` |
| A key is valid only with **exactly 8 characters**. WP Rocket sends it through `sanitize_key()`, which keeps only `a-z 0-9 _ -` (after lowercasing) | `inc/functions/options.php:436`, `inc/Engine/License/API/CustomerDataTrait.php:16` |
| On the first admin page after an install or a version change, WP Rocket checks the key with its server; if valid it saves it and **deletes the file** (not on multisite). **Installing over the same version does not trigger it:** a site without a saved license (`secret_key`) is then unlicensed until WP Rocket's settings are saved | `inc/admin/upgrader.php:33`, `inc/functions/options.php:457-614` |
| **A site that already has a license** may not take over the new one. *New version, same email:* the check passes without asking the server, the file is deleted and the **old key stays saved**. *Same version, other email:* the site counts as **unlicensed until WP Rocket's settings are saved**. *Same version, same email:* the file's key is used at once, unchecked; the file stays. *New version, other email:* taken over | `rocket_valid_key()`, `rocket_check_key()` (`inc/functions/options.php:429-470`), `inc/Engine/Admin/Settings/Settings.php:410` |
| Uninstalling on a multisite deletes the options of one site only (`delete_option` without `switch_to_blog`): the others keep their license | `inc/Engine/WPRocketUninstall.php`, `delete_plugin_data` |
| **No GitHub releases** (`has_releases: false`): `release:` is refused, with a license as without | `core/src/projects/registry.rs` |

### apvm: the design holds

| Question | Answer, in the code |
|---|---|
| Can the delivered copy differ from the cached one? | Yes, since 3.7.0. The cache write reads private copies (`FilesToStore::of_workspace`, `save_download`) or files already in the cache, **never the output directory** (`core/src/commands/cache.rs`, "Detached work") |
| Do all sources pass one point? | Yes: `BuildCommand::produce` (`core/src/commands/build.rs`) serves cache hits, clones, `--from-repo`, forks and `--repo`. `wp install` and napi get there through `Apvm::build` |
| Cache hits, waiting for identical builds? | Unchanged. The cache key, the locks and the stored file know nothing of a license; two builds that differ only in the license share one build |
| Can the zip be rewritten without unpacking it? | Yes: `ZipWriter::raw_copy_file` of `zip` 9.9.0 (the locked version). **Tried:** a 3009-entry zip made by `zip`, rewritten without one entry and with a new one: 15 ms (release build), contents, modes, times and names (UTF-8 too) equal after `unzip`, `unzip -t` clean, PHP's `ZipArchive` with `CHECKCONS` opens it |
| Time limit and cancel? | Nothing may be awaited after the first file is delivered (`produce`'s contract, `delivery_tests.rs`). So the rewrite runs without an await, like today's copies. Dropping a build before it leaves nothing |
| Rejected zips? | `apvm_sites::PluginPackage::inspect` already refuses damaged, ambiguous or duplicated entries, zip bombs and more than one root folder |

**Three traps found:**

- `apvm build` delivers to `.` by default, and WP Rocket's `.gitignore` has no `*.zip`. The next `--repo . --uncommitted` build copies the licensed zip as an untracked file and packs it, key included, into a normal zip (reproduced; `core/src/git/local/overlay.rs`). → D15, P2C, before any licensed zip can exist.
- `BuildOutput::to_source_artifacts()` lets a library caller store delivered files in a cache of its own. → D9.
- `BuildSucceeded` would report paths of the private folder. → P3.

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
| D2 | **Name:** your own label, 1 to 64 of `a-z 0-9 . _ -`, starting with a letter or digit. Examples and docs use a speaking one (`reseller`); the help says that it is free to choose and changes nothing | As inventory ids. A name like `normal` reads as a type of license |
| D3 | **Key:** exactly 8 of `A-Z a-z 0-9 _ -`, kept as typed. **Email:** at most 254 characters; one `@`; before it 1 to 64 of `A-Za-z0-9._%+-`; after it at least two labels of `A-Za-z0-9-` separated by dots, none empty, none starting or ending with `-`. Surrounding spaces are trimmed | None of these characters is special in PHP. An address with `'` is refused with a clear message. Length and characters are WP Rocket's own rules (§1) and catch wrong pastes |
| D4 | **PHP:** the values are still written through an escaping function (`\` and `'`) | Second barrier if D3 is ever relaxed |
| D5 | **Asking for the key:** on a terminal, a prompt that shows nothing. With `--key-stdin`, one line from a pipe. Neither: refused, naming `--key-stdin`. There is no `--key` | An argument ends up in the shell history and in `ps`. `config set token` does take one; that is not copied |
| D6 | **Prompt library:** `console` 0.16, `default-features = false, features = ["std"]`. `Term::read_secure_line` tried on Linux with a pseudo-terminal: shows nothing | `std` cannot do it, `rustix` only on Unix, and apvm runs on Windows. `indicatif` already brings this crate, in this version |
| D7 | **Storage:** `~/.apvm/licenses.json`, or the path in `APVM_LICENSES`. Details in P2A. A file others can read, a symbolic link or a broken file is **refused**, never repaired silently. Locking and replacing: the inventory's code, shared (P1B) | A secret. Refusing links also avoids a key landing in a dotfiles repository |
| D8 | **Only `wp-rocket`** accepts a license; others are refused before any network access. **Every source WP Rocket has works**, with `--no-cache` too. `--license` with `--warm-cache` is refused (nothing is delivered). A `licence-data.php` in the zip is always replaced; if the zip has none, one is added | |
| D9 | `to_source_artifacts()` and `to_source_artifacts_filtered()` return **nothing** for a licensed output. Storing that empty list fails with `at least one artifact is required`, so the docs say: check `output.license` first | "Never cached" also for library callers; a loud error is better than a stored key |
| D10 | **File name `wp-rocket-<version>-licensed-<name>.zip`, mode `0600`** (Unix). Inside the zip: `0644`, the time of the entry it replaces (else the zip default), placed last | You see from the name that it holds a key and whose. Two licenses do not overwrite each other, nor does a normal build (only one with a version chosen for it, such as `--ver 3.23.5-licensed-x`, could). WordPress uses the folder in the zip, not its name |
| D11 | **Fork PRs, `--repo` and `--from-repo` of others:** allowed once approved, as any build. No new question | Refusing would protect nothing: approved code runs as you and can already read the file (§3) |
| D12 | **What results show:** the license's name. `apvm build` also warns not to share the zip. Email only in `apvm license` output | |
| D13 | **`apvm uninstall`** keeps `~/.apvm`, licenses included, as it keeps the token. Its text does not change | Removing the last license deletes `licenses.json` |
| D14 | **Library:** the caller gives a `License` value; the core reads no default path. **napi takes a stored name only** | Same rule as config and inventory. One way in means one place where a key can come from |
| D15 | **`--uncommitted` leaves out licensed zips:** untracked files, and files newly added to the index, whose name matches `*-licensed-*.zip` or `.apvm-licensed-*.tmp` (any case, any folder). A committed one is built as committed, with a warning if it changed. One that appears while the changes are read refuses the build. One warning per file. The rule is wider than apvm's own names, so a copy such as `… (1).zip` is caught too | §1, first trap. A name is all there is to go by; a file left out by mistake is told |
| D16 | **An unknown license name is never repeated**, and refused arguments of `apvm license` or next to `--license` are not quoted, on stderr either. **With `--license`, a value that contains any stored key** (ASCII case ignored) **is refused** before anything is done or shown (`LicenseStore::get_unless_typed`). Also when a branch such as `features/x` contains the key `features`: real keys look random, and the error names the way out (the commit, a group instead of a site, another name). Compared as typed: a key in the working directory's path refuses nothing | It may be the key, typed in the wrong place |

## 3. Security: what this protects, and what not

**Protected:** the cache, build scripts, npm and composer (the key is not in the environment, the workspace or any argument), shell history, `ps`, text, `--json`, `--verbose`, `RUST_LOG` output, run logs, errors and Rust `Debug`.

**Not protected, on purpose:**

- Any program running as you can read `licenses.json`, **including approved fork code and the npm/composer scripts of any build**. File modes separate users, not programs. An encrypted file would need its own secret; the system keychain would need a large dependency and does not work on servers and CI.
- Whoever has the zip has the key. So do the administrators of the sites it is installed on, until WP Rocket deletes the file (§1).
- **A licensed zip in a clone** is left out by its name only (D15). It is packed if you rename it, unpack it there, or commit it.
- A key of 8 characters can be guessed from the zip's SHA-256 by someone who has the email and the same build. That hash appears in the CLI's error for an upload that arrived damaged (`upload_corrupted`), in napi's `installBuild()` report (`packages[].sha256`), and in events and a run log if you install the licensed zip later with `--zip`. Documented. A licensed install would tell it twice more, in the run log's `package` line (`package_record`, `sites/src/ops/words.rs`) and in the output of `staging verify` (run log and events): P6 hides both, through `PluginPackage::holding_secret()`.
- Windows has no `0600`: the file is as private as your profile folder, like `config.json` with the token.
- The key stays in memory until apvm exits; no wiping.

**Leftovers after a kill or Ctrl-C** (all readable only by you): `.licenses.json.*.tmp` next to `licenses.json`, with keys, until the next `license add` or `license remove` that finds its license; `.apvm-licensed-*.tmp` in the output directory (a window of milliseconds, the key goes in last; D15 covers it); an `apvm-license-*` folder in the temporary directory, **without a key**, which no sweep removes; the private `apvm-deploy-*` folder of `wp install`, with the licensed zip, removed by a later install after 24 h on Unix, but on Windows only by hand; the staging folder on the site (`0700`, the plugin files' owner's), also with the zip, removed by a later install after 24 h. These are today's rules (`deploy/private_dir.rs`, `sites/src/remote/staging.rs`).

## 4. Phases

"L-P1", "L-P2A", … are the phases of [install-build-limits](install-build-limits.md).

| Phase | Depends on | Parallel with | Effort | Difficulty |
|---|---|---|---|---|
| P1 core: `License`, the PHP file, the zip's name | – | P1B | S | low |
| P1B sites: private files, shared | – | P1 | S | medium |
| P2A core: the store | P1, P1B | P2B, P2C | S | medium |
| P2B core: put a license into a zip | P1 | P2A, P2C | S | medium |
| P2C core: `--uncommitted` leaves out licensed zips | P1 | P2A, P2B | S | low |
| P3 core: licensed builds | P2B, P2C | P2A, P4A | M | high |
| P4A CLI: `apvm license` | P2A | P3 | M | medium |
| P4B CLI: `apvm build --license` | P3, P4A, L-P2A | P5A | S | low |
| P5A core: licensed installs | P3, L-P1 | P4B | XS | low |
| P5B CLI: `apvm wp install --license` | P4B, P5A | P6 | S | low |
| P6 napi | P2A, P5A, L-P2B | P5B | S | medium |
| P7 release | all | – | XS | low |

After every phase develop is complete: P1 to P3 add nothing a user of the CLI or Node.js can reach, except the protection of P2C, which comes first; P4A documents storing only; P4B, P5B and P6 each document the option they add.

**Stack:** as it is (Rust edition 2024, `zip` 9.9.0, `clap` 4.6, `serde_json`, `tempfile`, napi 3, vitest 5) plus `console` 0.16 as a direct dependency (P4A; on Windows only).

**Every phase:** the validation of `AGENTS.md`, with `RUSTDOCFLAGS="-D warnings"` for `cargo doc`, as CI does; docs in the same change, as listed; `APVM_CACHE_DIR`, `APVM_INVENTORY` and, from P4A on, `APVM_LICENSES` set to throwaway paths; only fake keys (`fakekey1`) and `example.test` addresses. Every function documented and tested. "Done when" always includes: the validation passes.

### P1 — Core: `License` and the PHP file

**Goal:** a validated license whose key cannot be printed by accident, WP Rocket's file made from it, and one place for the names of licensed zips.

**New `core/src/license.rs`** (`pub mod license` in `lib.rs`; re-export `License`, `LicenseError`):

```rust
/// Private fields; Clone, PartialEq, Eq. Debug is written by hand and shows the name only: email: "***", key: "***".
pub struct License { name: String, email: String, key: String }

impl License {
    pub fn new(name: &str, email: &str, key: &str) -> Result<Self, LicenseError>; // trims, then D2, D3; then the name must not contain the key
    pub fn check_name(name: &str) -> Result<(), LicenseError>;   // trims, D2; for P4A, which has no key yet
    pub fn check_email(email: &str) -> Result<(), LicenseError>; // trims, D3
    pub fn name(&self) -> &str;
    pub fn email(&self) -> &str;
    /// The secret itself: only for what must hold it. Never log or print it.
    pub fn expose_key(&self) -> &str;
}

/// A file a license adds to a plugin. Debug hides `content`.
pub struct LicenseFile { pub name: &'static str, pub content: String }
```

`LicenseError` (`thiserror`, `#[non_exhaustive]`), with these messages. The first four **never repeat the value**: it may be a key typed in the wrong place.

| Variant | Message |
|---|---|
| `InvalidName` | `invalid license name: use 1 to 64 lowercase letters, digits, '.', '_' or '-', starting with a letter or digit` |
| `InvalidEmail` | `invalid license email: use a plain address such as name@example.com` |
| `InvalidKey` | `invalid license key: a WP Rocket key has exactly 8 characters (letters, digits, '_' or '-')` |
| `NameHoldsKey` (ASCII case ignored; names are shown everywhere) | `invalid license name: it must not contain the license key` |
| `NotSupported { project }` | `'{project}' takes no license: only wp-rocket does` |

No `Display` and no `Serialize` on `License`.

**New `core/src/license/names.rs`** (`pub(crate)`), used by P2B, P2C and P3, so that writer and filter cannot drift apart:

```rust
pub(crate) const TEMP_PREFIX: &str = ".apvm-licensed-";
pub(crate) const TEMP_SUFFIX: &str = ".tmp";
/// wp-rocket-3.23.5.zip, reseller → wp-rocket-3.23.5-licensed-reseller.zip
pub(crate) fn licensed_name(filename: &str, license: &str) -> String;
/// D15. By bytes, ASCII case ignored: the name need not be UTF-8.
pub(crate) fn may_hold_license(file_name: &OsStr) -> bool;
```

They have no caller but the tests yet: one `#[cfg_attr(not(test), expect(dead_code, reason = "…"))]` on `mod names` in `license.rs` keeps clippy quiet. P2B and P2C leave it; P3 removes it when it adds the last caller (P2B: the same attribute for `embed`, until P3).

**`core/src/build/plugins/mod.rs`:** new `Builder` method, default `None`:

```rust
/// The file that carries `license`, for the plugin's root folder in the zip.
/// `None` (default): the plugin takes no license.
fn license_file(&self, _license: &License) -> Option<LicenseFile> { None }
```

**`core/src/build/plugins/wpr.rs`:** implement it: name `licence-data.php`, content = the current upstream file, byte for byte, with the two values filled in through `php_quoted(value: &str) -> String` (single quotes; `\` → `\\`, then `'` → `\'`).

**`core/src/projects/registry.rs`:** `ProjectRegistry::license_file(&self, project: &str, license: &License) -> Result<LicenseFile>`: `ProjectNotFound`, or `NotSupported`. The one check used by every front end.

**Errors:** `Error::License(#[from] LicenseError)`, `#[error("{0}")]`, in `core/src/error.rs`; `deploy::error_code` → `invalid_input`; `napi/src/error.rs`, `core_error_status` → `InvalidArg` (its `match` is exhaustive, so this belongs here).

**Tests:** each rule at its limits (names of 0/1/64/65 characters; keys of 7/8/9 characters, with `_` and `-`, with `.` or a space inside (refused); emails of 254/255, two `@`, no dot, `a..b@x.yz` accepted, non-ASCII refused). Hostile values refused for every field: `a');system('id');//`, `\`, `'`, `"`, `$x`, `<?php`, `?>`, newline, CR, NUL, a right-to-left mark, full-width letters. `php_quoted` on its own with the same values. The generated file against a golden string. `{:?}` of `License`, `LicenseFile` and of each error holds no key, that of `License` no email either. Only `wp-rocket` returns a file. `may_hold_license`: true for every `licensed_name` (longest version and name included), for `… (1).zip`, upper case, the temporary name; false for `wp-rocket-3.23.5.zip`, `licensed.zip`, `a-licensed-b.txt`, `.apvm-config-x.tmp`. **PHP** (when `php` is installed, else a message and return, as the `zip` test in `wpr.rs` does): `php -l` accepts it; included with `ABSPATH` defined, the constants have the values; an already defined constant wins; without `ABSPATH` nothing is printed; `php_quoted` of every hostile value evaluates to exactly that value.

**Docs:** `core/README.md` (Plugin Builders, Error Handling).

**Done when:** the tests pass and nothing visible has changed.

### P1B — Sites: private files, shared

**Goal:** the inventory's file handling can be used for another file, and the inventory behaves exactly as before.

**Move** from `sites/src/inventory/io.rs` to the new `sites/src/private_file.rs` (`pub mod` in `lib.rs`; apvm-core already depends on apvm-sites), with their docs:

- locking: `InventoryLock` (as `FileLock`), `wait_for_lock`, `poll_lock`, `open_lock_file`, `LOCK_WAIT`, `LOCK_POLL_MIN`, `LOCK_POLL_MAX`, `LOCK_SUFFIX`;
- opening: `FileKind`, `Opener`, `open_existing`, `open_matching`, `regular_file_metadata`, `file_kind`, `same_entry`, `open_options`, `no_follow`, `OPEN_ATTEMPTS`, `KEPT_CHANGING`;
- writing: `replace_file` (as `replace`), `TempPath`, `temp_name`, `TEMP_COUNTER`, `create_private`, `create_parent`, `private_file`, `private_dirs`, `sync_dir`;
- paths: `check_path`, `check_target`, `file_name`, `portable_name`, `sibling`, `parent_dir`.

**Stays** in `io.rs`: everything about content (`load…`, `save…`, `update…`, `Fingerprint`, `read_capped`, `check_size`, `parse`, `env_override`), all `…_CONTEXT` constants, `VERSION_CHECK_CONTEXT`.

**API:**

```rust
/// What a caller's errors say was being done, e.g. "cannot read the inventory".
pub struct Contexts { pub path: &'static str, pub dir: &'static str, pub read: &'static str,
                      pub write: &'static str, pub open_lock: &'static str, pub lock: &'static str }

#[derive(Debug, thiserror::Error)] #[non_exhaustive]
pub enum FileError {
    NotAFile { path: PathBuf, found: FileKind },
    Busy { path: PathBuf, waited: Duration },                        // path: the lock file
    Io { context: &'static str, path: PathBuf, source: io::Error },
}

pub const LOCK_WAIT: Duration; // 10 s
pub fn check_path(path: &Path, contexts: &Contexts) -> Result<(), FileError>;
pub fn check_target(path: &Path, contexts: &Contexts) -> Result<(), FileError>;
/// Without following a link; None: nothing there. The caller reads, and may inspect, the open file.
pub fn open(path: &Path, contexts: &Contexts) -> Result<Option<File>, FileError>;
/// Creates missing folders (0700) and the lock file (0600). Released on drop.
pub struct FileLock { … }
impl FileLock { pub fn acquire(path: &Path, wait: Duration, contexts: &Contexts) -> Result<Self, FileError>; }
/// Private temp file, `write`, sync, rename, sync the folder. The caller holds the lock.
pub fn replace(path: &Path, contexts: &Contexts, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<(), FileError>;
```

`file_name` and `sibling` return `io::Result`; their callers add `contexts.path`. `sibling`, `open_existing`, `LOCK_SUFFIX` and `KEPT_CHANGING` are `pub(crate)`.

**`io.rs` after it:** one `const CONTEXTS: Contexts` made of today's constants; a private `inventory_error(FileError) -> Error`, used through `map_err` (no public `From`: a plain `?` would turn the error of any private file into an inventory error; `NotAFile` → `InventoryNotAFile`, `Busy` → `InventoryLocked`, `Io` → `InventoryIo`, field by field, so every message stays); thin private `InventoryLock`, `replace_file`, `open_existing`, `check_target` with today's signatures, and the public `check_path`; `pub use` of `FileKind` and `LOCK_WAIT`, so no public path changes.

**Tests:** `sites/tests/inventory_io.rs`, the CLI's and napi's tests: unchanged. In `sites/src/inventory/io/tests.rs`, six tests call only moved functions and **move with them** to `private_file/tests.rs`, their assertions the same but for the error's name (say so in the commit message): `temp_names_are_hidden_and_unique`, `a_leftover_temp_file_is_skipped_never_overwritten`, `lock_and_parent_names`, `a_zero_wait_polls_a_busy_lock_exactly_once`, `a_busy_lock_is_polled_again_until_free_within_the_wait`, `same_entry_tells_files_apart`. All others stay as they are; what they still name comes from a `#[cfg(test)] use`. New: `open`, `FileLock` and `replace` with other `Contexts` (each context reaches its error), modes `0600`/`0700`.

**Docs:** module docs of both files; the module list in `sites/src/lib.rs`.

**Done when:** the tests of the workspace pass with no change but the six moves, and `git diff` shows no changed message.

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
    // Every error is a LicenseError.
    pub fn list(&self) -> Result<Vec<License>, _>;  // sorted by name; missing file: empty
    pub fn get(&self, name: &str) -> Result<License, _>;
    pub fn check_writable(&self) -> Result<(), _>;  // creates nothing; for P4A, before it asks
    pub fn add(&self, license: License, replace: bool) -> Result<bool, _>; // true: replaced one
    pub fn remove(&self, name: &str) -> Result<License, _>;
    pub fn remove_unchanged(&self, license: &License) -> Result<bool, _>;  // after a question; compares under the lock
}
```

File: `{"version": 1, "licenses": [{"name": "reseller", "email": "qa@example.test", "key": "fakekey1"}]}`, through private serde structs with `deny_unknown_fields` (the only place that serializes a key). Read `version` first, so a newer file is recognized before its unknown fields fail.

Opening, locking and replacing are P1B's. The store adds only:

- **Read:** `private_file::open`; on the open file check the mode (Unix: any bit of `0o077` → refused) and the owner (another user's → refused, but root may read it: a host's `~/.apvm` in a container), then read at most 1 MiB. An empty file is not valid. A leading BOM is accepted. Every entry goes through `License::new`; names must be unique. No lock: a save is one rename.
- **Write (`add`, `remove`):** `check_writable`: `check_target`, and the file must be valid and one's own, root included; without one, root is refused when the nearest existing folder is another user's (`sudo apvm` must not lock you out, not even with its lock file). Then `FileLock::acquire(…, LOCK_WAIT)`; load; delete leftovers; change; `replace`. Its closure, **before it writes the key**, refuses when the new file is not private or not one's own (a file system without modes). A failure leaves the old file whole. The lock is never held while a user is asked something.
- **Leftovers:** a killed write leaves `.licenses.json.<pid>.<n>.tmp`, key included. The next change deletes such files under the lock (`private_file::remove_leftovers`; the inventory does not use it).
- Removing the last license deletes the file (`private_file::remove`); the lock file stays.

New `LicenseError` variants. `LicenseError::code() -> Option<&'static str>`: `invalid_input`, but for `Locked` and `Io` `None`, for the fallback of the command (`build_failed` in a build; napi: `GenericFailure`).

| Variant | Message |
|---|---|
| `NotFound { known }` | `no license has that name (stored: {known})`, or `(none is stored; add one with 'apvm license add')`. **Never the name asked for** (D16) |
| `Exists { name }` | `a license named '{name}' exists already` |
| `File { path, reason }` | `license file '{path}' {reason}` |
| `Locked { path, waited }` | `license file '{path}' is locked: another apvm held it for 10 s` |
| `Io { context, path, source }` | `{context} '{path}': {source}`, e.g. `cannot read the license file '…': …` |

Reasons: `is a symbolic link, which apvm does not follow` · `is not a regular file` · `can be read by other users (mode 0644): run chmod 600 on it, or, if that has no effect, point APVM_LICENSES at a file on another file system` (`used` instead of `read` for a mode such as 0620) · `belongs to another user: run apvm as that user, or point APVM_LICENSES at another file` · `cannot be created: the folder '…' belongs to another user; run apvm as that user, or point APVM_LICENSES at a file elsewhere` · `is larger than 1 MiB` · `would be larger than 1 MiB` · `was written by a newer apvm (version 2): update apvm` (no number from 1000 on: it may be a key) · `is not valid (line 3, column 14): fix it, or delete it and add the licenses again` · `is not valid (licenses[1].key): …` · `cannot be made private on this file system: point APVM_LICENSES at a file on another one`. **Never pass on serde's message:** it quotes values, a key included.

**Tests** (temp folders): round trip; missing and empty file; replace; duplicate; remove, last one; names listed in order. Mode `0600` after each write, and under umask 0; modes `0644`, `0640`, `0604` refused. Link, dangling link, directory, socket, link as lock file: refused with the store's own message. Each broken file: its message holds no part of the key (also for a key in the wrong field, a wrong type, an unknown field, UTF-16). `NotFound` for `fakekey1`, with and without stored licenses: neither `Display` nor `Debug` holds it. Newer version. Eight threads and two processes adding different licenses: all are there. A failed write keeps the old file and leaves no temp file. `env_override` unset, empty, set (pure helper, as in the inventory).

**Docs:** `core/README.md` (new section "Licenses").

**Done when:** the store works from Rust; no front end uses it yet.

### P2B — Core: put a license into a zip

**Goal:** from a zip and a `LicenseFile`, a complete new zip under its final name, or nothing.

**New `core/src/license/embed.rs`** (`pub(crate)`), one function that ends with the rename:

```rust
/// Returns the new zip's size. Not async: P3 must not wait here.
pub(crate) fn embed(source: &Path, root: &str, file: &LicenseFile, target: &Path) -> Result<u64>;
```

A `tempfile` in the target's folder (`TEMP_PREFIX`, `TEMP_SUFFIX`; mode `0600`, removed when dropped); open `source` with `ZipArchive`; copy the comment (`set_raw_comment`); for each index `by_index_raw` + `raw_copy_file`, except the entry whose `name_raw()` is `<root>/<file.name>` (keep its `last_modified()`); then `start_file` with `Deflated`, `0644` and that time, write the content; `finish`; read the size; `persist` (atomic, replaces an existing file). No `sync_all`: today's deliveries do not sync either, and a lost zip is built again. Errors: `Error::Build` through `fs::naming`, naming the target and never the temporary file.

`source` was inspected by the caller (P3), so names are unique and there is one root folder.

**Tests:** entries, bytes, modes, times and comment equal except the one entry; replaced (exactly once, last, `0644`, time kept) and added when missing; a zip made by this crate's `create_zip_archive` and one made by the `zip` program (when installed); stored and deflated entries, directories, UTF-8 and old-code-page names; the result passes `PluginPackage::inspect`; two runs give the same bytes; an existing target (also a symbolic link: the link is replaced, its target untouched); a folder in its place, a missing output folder and a truncated source leave no `.apvm-licensed-*`; mode `0600` under umask 0.

**Docs:** none but the code's.

**Done when:** `embed` is proven; nothing calls it.

### P2C — Core: `--uncommitted` leaves out licensed zips

**Goal:** no zip with a key gets from a clone into a build by itself (D15), before apvm can make such a zip.

**`core/src/git/local/overlay.rs`:**

- New `OverlayWarning::LicensedZip(PathBuf)`: `Skipped '{path}' (its name says that it holds a license key, which must not end up in a build)`.
- `classify_untracked`: a **regular file** whose last component is `names::may_hold_license` → `Skipped(LicensedZip)`. Links, folders and special files keep their own warnings. `git ls-files --others` lists every file, so an output directory inside the clone is covered.

**`core/src/git/local/overlay/tracked.rs`, `capture`:** the same for files newly added to the index (`git add .`): entries with old mode `000000` and such a name join `submodules` in the excluded pathspecs, and give the new warning. A committed one is built as committed, with a warning (`LicensedZipChange`) if it changed: its new content, and a key in it, is in no commit. If the patch still leaves a regular file with such a name (written after the changed paths were listed), the build is refused.

**Nothing else to do:** the build reports each `OverlayWarning` as `BuildEvent::Warning`, which already reaches the text output (`⚠ …`), `--json` (a `build` notice; `apvm wp install` too) and napi's progress events (`warning`). There is no "dirty clone" check in apvm that such a file could trip.

**Tests** (`overlay/tests.rs`, fake zips): at the root, in `out/`, upper case, the temporary name; staged, staged and changed again, `git add -N`; each: not in the clone, one warning, the other files are there. A committed one stays, without a warning. A clone whose only change is such a zip: `is_empty()`. A link and a folder with such a name keep their own warnings. The message, with a control character in the path. `local_build` tests: the warning is reported as an event. One `--json` sample of a `--uncommitted` build with the notice.

**Docs:** `--uncommitted` in the help (`OriginArgs`, and the long help of `build`), `cli/README.md`, `SKILL.md`, `references/git-refs.md`, `core/README.md`, `napi/README.md` (`includeUncommitted`): files named `*-licensed-*.zip` are left out with a warning, as untracked symlinks are.

**Done when:** no such file, untracked or newly added, reaches a build, and every other test of the overlay passes unchanged.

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
    let limit = request.limits.step;
    // Keeps the real output directory; refuses one in the cache.
    let stage = Stage::replacing_output_of(&mut request, &self.config.cache_dir)?;
    let mut produced = self.produce_plain(request, &HoldSuccess(reporter), warm_cache).await?;
    let inspect = stage.inspect(&produced.output, hints);
    let package = within(limit, Some(step::ADD_LICENSE), inspect).await?; // the last await
    stage.deliver(&mut produced.output, &package, &license, &file, reporter)?;
    Ok(produced)
}
```

**New `core/src/commands/licensed.rs`:**

- `Stage`: a temporary folder (`apvm-license-`, `0700` set at creation as in `private_dir.rs`) and the real output directory. It only ever holds unlicensed zips.
- `HoldSuccess`: a `ProgressReporter` that passes every event on but `BuildSucceeded`, whose paths are the stage's.
- **Not into the cache:** an output directory in the cache directory is refused (`Error::Cache`, naming both) before any work, and again right before the zip is written. In a cached build's own folder, `ArtifactStore::repair` would take the licensed zip for that build after the database is lost. Real paths are compared (`build::fs::real_path`: missing folders, links, `..`), with the cache off too.
- `Stage::inspect`, in the limited step `add the license`: (a) exactly one artifact, else `Error::Build`: WP Rocket has no variants, and with several a failure could leave half of them delivered; (b) `apvm_sites::ops::staging::inspect` the staged zip (a refusal names the file, not the temporary folder).
- `Stage::deliver`, **not async**, so nothing can be awaited in it: (c) `create_output_dir`, `embed` to `licensed_name(filename, license.name())`; (d) set `output.license`, `result.build_dir` and the artifact's `path`, `filename`, `size` (`origin` stays: `cache` or `built` is still true); (e) report `StepCompleted` with the label `Added license '<name>'` (command text: `licence-data.php`), then `BuildSucceeded` with the final paths. The root folder comes from `package.slug()`.
- `refuse_warm`: `Error::Cache`, as `local_build::refuse_warm` (kept total; no request can ask for it).

4. `to_source_artifacts*`: empty when `license` is set; say so in the docs (D9).

**Locks and cache write** stay in `Produced` and happen after delivery, as today. A build stopped at its limit between building and delivering loses its cache write too; accepted: a window of well under a second.

**CLI, only what the new field forces:** `cli/src/commands/build/json.rs`, `Built` gets `license: Option<String>` after `from_repo` (`null` without one); test literals of `BuildOutput` get `license: None`; regenerate the samples with a finished build; `references/json.md` names the field.

**Test support:** `delivery_tests::SourceBuilder` makes a zip that is only the file `f`, and takes no license. Give it two more fields: `plugin_zip: Option<PathBuf>` (its build step copies this real plugin zip instead of `f`) and `license_file: bool` (it returns a `LicenseFile`). Both default to off, and every use of it ends with `..default()`, so the existing tests stay as they are. `imagify` and the like are tested with the real registry.

**Tests** (new `core/src/commands/build/license_tests.rs`, on `delivery_tests::Fixture::building`):

- For each of: fresh build, cache hit, `--no-cache`, `--repo`, `--from-repo`, approved fork: the output has the key, `origin` is right, the output directory holds only `*-licensed-<name>.zip`.
- **The clone trap:** a licensed build delivered into the clone (its root, and `out/`), then a plain `--uncommitted` build of it with a builder that packs the whole checkout: the key is neither in the workspace nor in any entry of the zip, zips inside it unpacked too; the warning is told.
- **The key is nowhere else:** walk the cache directory, the build's temp folders and all events; search raw bytes and every unpacked zip entry. The cached zip has the same SHA-256 as after a build without a license.
- Licensed, then plain, then with another license, into one folder: one single build ran, three correct zips side by side.
- A plain and a licensed build at the same time share one build (extend `turn_tests` style).
- Build limit and drop before delivery: no file in the output directory. `never_waits_after_delivery` for a licensed build.
- `imagify` and `backwpup` refused with nothing cloned; an unknown project keeps its own error; `release:` of `wp-rocket` is refused as without a license.
- A zip that is no plugin package, or two artifacts: error, nothing delivered. An output directory that is a file: error naming it.
- Exactly one `BuildSucceeded`, last, with existing paths.
- `to_source_artifacts` empty; `{:?}` of request and output without the key.

**Docs:** `core/README.md` (`BuildRequest`, `BuildOutput`, pipeline).

**Done when:** all of these pass and no existing test changed, except for the new field in struct literals and samples.

### P4A — CLI: `apvm license`

**Goal:** the three commands, in text and `--json`.

**Files:** new `cli/src/commands/license.rs` (arguments, `execute`, `reply`) and `license/{key.rs,json.rs,tests.rs}`; `commands/mod.rs`; `main.rs` (`Commands::License`, dispatched early like `config`: no GitHub client); `paths.rs` (`licenses_file(env_override)`, like `inventory_file`); `prompt.rs`; `usage.rs`; root and CLI `Cargo.toml` (`console`).

**Help of `<NAME>`** (`add`): `A name of your own choice for this license, such as 'reseller': --license takes it later. It only tells your licenses apart; it is not a type of license`. Of `license` itself: what is stored, where, and that the key is never shown. No value parser on any `<NAME>`: clap would quote the value; `License::new` and the store check it.

**Asking** (`prompt.rs`): `hidden_line(prompt) -> io::Result<Option<String>>`: `None` unless stdin **and** stderr are terminals; else write the prompt to stderr and read. Unix (`prompt/hidden.rs`): `rustix::termios` on stdin, not `read_secure_line`, which leaves echo and signals to the shell (after Ctrl-Z and `fg` bash showed the key, after Ctrl-C dash kept the echo off): `ECHO` and `ISIG` off and Ctrl-C as end of line (`VEOL`) before the prompt, the mode restored on every way out, then the signal raised. Each call is repeated on `EINTR`, which macOS gives a background job once it is resumed. **Windows:** `read_secure_line` of 0.16.8 (locked) ignores Backspace (it waits for `Key::Char('\x08')`, but the key arrives as `Key::Backspace`), so read `Term::read_key()`, which shows nothing there, in a loop of our own: `fn edit_hidden(next: impl FnMut() -> io::Result<Key>) -> io::Result<String>` (`Enter` ends, `Backspace` removes the last character, `Char` adds, the rest is ignored), then end the line. Compiled for `any(windows, test)`, so its tests run everywhere. Check both terminals first: without one, `console` returns an empty string or `Key::Unknown` forever. Order: check the name (`License::check_name`), that a change is possible (`LicenseStore::check_writable`) and that the name is free (or `--replace`), then email (`License::check_email`), then key; the store checks again under its lock.

- **Email:** `--email`, else asked (`License email: `, shown); no terminal: refused, naming `--email`.
- **Key:** terminal: `License key (not shown): `, whether or not `--key-stdin` is given. Pipe with `--key-stdin`: read at most 1 KiB; one line, its line end and surrounding spaces dropped; empty, a second non-empty line, or not UTF-8 → refused without quoting. Pipe without the flag: `the license key can't be asked for: stdin and stderr are not terminals; pass --key-stdin and pipe the key`. An empty answer at the prompt: `InvalidKey`.

**Texts:**

```text
$ apvm license add reseller --email qa@example.test
License key (not shown):
Saved license 'reseller' (qa@example.test).          # Replaced license 'reseller' (…).
$ apvm license list
  NAME      EMAIL
  reseller  qa@example.test

File: /home/u/.apvm/licenses.json
$ apvm license list                                # empty
No licenses stored. Add one: apvm license add <NAME>
$ apvm license remove reseller
Remove license 'reseller' (qa@example.test)? [y/N] y
Removed license 'reseller'.
```

Refusal hint for `Exists`: `pass --replace to replace it`. Declined, or changed during the question: as `group remove` (exit 0, `aborted`, `operation: "license remove"`; `inventory_changed`). Not a terminal without `-y`: `confirmation_required`.

**JSON:** add `{license: {name, email}, replaced: bool}` · list `{file, licenses: [{name, email}]}` · remove `{removed: {name, email}}`. No field for the key, not even masked: the documents then need no rule about it. New fallback code `license_failed` (I/O). A symlinked or broken file is `invalid_input`; its messages are safe (P2A), so no `Redacted` is needed.

**`usage.rs`:** `apvm license add reseller fakekey1` makes clap quote the key, on stderr too. When a word of the arguments starts with `license` or `licence` (found as `names_config` finds `config`) and no other command comes first (only apvm's own flags before it, else unsure: redacted), `end` replaces clap's error at its start by one of the same kind that carries only `ContextKind::Usage` (as `guidance` builds one) and a tip that says so and how the key is given; text and document then come from it. Not for `--help`, `--version` and the help shown when a subcommand is missing: they quote nothing. **Tried** with clap 4.6.10 (locked): `error: unexpected argument found`, then usage and `try '--help'` as before, exit code 2; also for `--key fakekey1`, `--key=fakekey1`, `--key-stdin=fakekey1`, `--fakekey1` (clap's tip would quote it), `license fakekey1`. `config` stays as it is: its text is a contract. `--license` starts with `-` and is not affected; clap does not quote its value.

**Tests:** unit: each text and document, stdin rules, order of the questions, declined; `edit_hidden` (Backspace also on an empty line, other keys, an error). `cli/tests/cli_license.rs` with the real binary: pseudo-terminal (`common::terminal`): the typed key does not appear on it, also with `--json`; `--key-stdin`; file mode; `APVM_LICENSES`; broken, readable and linked file; `RUST_LOG=trace` and `--verbose`: no key in any output. `cli_json/license.rs` with samples for each command (main, `replaced`, `empty`, `refused`, `aborted` where a terminal allows) and `private.rs`: no sample may hold the tests' fake key. `usage.rs`: every form above, in text and document, without the key; other commands' errors unchanged. `license remove fakekey1`: no output holds it. `cli_lifecycle.rs`: after `apvm uninstall` the file is still there.

**Docs:** `SKILL.md` (description, default paths, command section, `APVM_LICENSES`, errors), `references/json.md` (documents, code, `aborted` operations, the sentence on secrets outside `config`), `cli/README.md` (command, environment, default paths), root `README.md` (feature, environment), `AGENTS.md` (command list, flags, environment variables, cache isolation: `APVM_LICENSES`). No new skill file, so the `SKILL_FILES` lists stay.

**Done when:** a license can be added, listed and removed on all platforms' CI, and no output of any run of these tests holds the key.

### P4B — CLI: `apvm build --license <NAME>`

**Goal:** the issue, from the command line.

- `cli/src/commands/build.rs`: `license: Option<String>`, `--license <NAME>`, **on `BuildArgs`**. Not on `SourceArgs`, which `wp install` flattens: until P5B it would accept the option and ignore it.

  > Put this stored WP Rocket license into the delivered zip (see `apvm license`)
  >
  > Only for wp-rocket. The zip is named `…-licensed-<NAME>.zip` and holds your key: do not share it. The build is cached without the license.

  Add `"license"` to `warm_cache`'s `conflicts_with_all`.
- `commands/license.rs`: `pub fn stored(name: &str, typed: &[Typed], file: &Path) -> apvm_core::Result<License>`. `BuildArgs::run` calls it first, before the plugin is looked up, with all that was typed (`SourceArgs::typed`, `OriginArgs::typed` and the output; D16), then `registry.license_file(…)`, before `--repo` is opened and the header is printed. `execute` and `reply` get the licenses path from `main.rs`. The `Job` holds the `License`, so an approved retry uses the same one.
- The name is shown only once the store has found it (D16): before that, errors, header and logs do not hold it.
- Header: `  License: reseller` after `Variants`. Summary (`build_summary`, shared): `  License: reseller` after `Version`. Then, for `apvm build` only, a warning on stderr: `The zip holds the key of license 'reseller': do not share it.` With `--json` it is a notice of kind `license_in_zip`.

**Tests:** arguments and conflicts; `wp install … --license x` is refused as an unknown argument; header, summary, warning and notice, present only with a license; unknown name (lists the known ones), unsupported plugin, unreadable file: refused with nothing built. `--license fakekey1`: the key is in no output, in text, with `--json`, `--verbose` and `RUST_LOG=trace`, nor when clap refuses another argument beside it. JSON samples `build--license`, `build--license-unknown`, and `Built.license`. **E2E, `cli/tests/cli_license_build.rs`:** the real binary builds a small WP Rocket stand-in (`wp-rocket.php` with the include of §1, upstream's `licence-data.php`), reached as `https://github.com/wp-media/wp-rocket.git` through git's `insteadOf` as in `cli_json/build.rs`; a stand-in `composer`; real `rsync` and `zip` (skipped with a message where missing). Build with a license, again from the cache, without one; then the clone trap of P3 with `--repo . --uncommitted`. Then: PHP reads the right constants from the unpacked zip; the key is in no file under the home, the cache, `TMPDIR` or in any output, except `licenses.json` and the licensed zip (zips searched unpacked).

**Docs:** `SKILL.md` (build section, plugin table), `json.md` (field, notice), `cli/README.md`, root `README.md`, `AGENTS.md` flag list. All with §3's points on zips lying in a clone and on sites that already have a license (§1).

**Done when:** a licensed zip can be built from every source, and the E2E test finds the key only where it belongs.

### P5A — Core: licensed installs

**Goal:** an install can build its package with a license.

`core/src/deploy.rs`: `BuildPackageRequest::license: Option<License>` (`#[non_exhaustive]`, so compatible), setter, passed on in `build_request`; `log_line` ends ` license 'reseller'` (through `log_quoted`), **after** the limits that L-P1 appends; `BuildPackageRequest::check_license(&registry, cache_dir)` checks all that a licensed install needs before any site is contacted: `registry.license_file`, and that the system's temporary directory, where the package is built, is not in the cache (`Error::Config`). `Apvm::install_build` calls it, but the CLI and napi run the steps themselves and must call it too (P5B, P6); `error_code` as P1.

**Tests:** as those of `from_repo` in `deploy/tests.rs`: passed on, also after an approval; log line without the key or email and unchanged without a license; an unsupported project refused before the engine is asked; the packages point at `…-licensed-reseller.zip` and the folder is gone afterwards.

**Docs:** `core/README.md` (deploy section).

**Done when:** `Apvm::install_build` installs a licensed package, and an install without a license writes the same log line as before.

### P5B — CLI: `apvm wp install --license <NAME>`

**Goal:** the same option for installs.

- Move the field from `BuildArgs` to `SourceArgs`; `apvm build` does not change.
- `wp/install.rs`: `mut_arg("license", …requires("plugin"))`, as its siblings, with its own help (built only after the confirmation; the uploaded and temporary copies are removed). `prepared` reads the license first (`SourceArgs::stored_license` with everything else typed: origin, `--zip` paths, site, group and server ids; D16) and calls `BuildPackageRequest::check_license` with the configuration's cache directory **before any site is reached**, also with `--dry-run`. The licenses path and a reader of the cache directory come with `BuildContext`; neither file is read without `--license`.
- `build` and `wp install`: any typed value (`BuildArgs::typed`, `InstallArgs::typed`: the list searched for keys) that starts with a dash (`-`, `–`, `—` and their like) and `license` or `licence` is refused as a usage error, unrepeated: clap takes a pasted `–license KEY` for values when an argument is forgotten or an option before it has none (`-s –license KEY develop`).
- `wp/install/build.rs`: `ApvmPackager::license(…)`; `source_text`: `(built after confirmation; cache used when possible; license reseller)`; the summary line comes from P4B. No "do not share" warning: the file is temporary.
- `wp/install/json.rs`: `Source.license` (name or `null`); `Built.license` is there since P3.
- Say in the docs: constants in `wp-config.php` win; on multisite the file stays; what WP Rocket does over the same version and on a site that already has a license (§1). To start afresh, install with `--if-installed reinstall`: it deletes WP Rocket's data, the old license included (`wp_rocket_settings`; on a multisite, one site's).

**Tests:** as those of `--from-repo` (`install/tests/from_repo.rs`): refused with `--zip` only; source line; run log; unknown license, unsupported plugin and a temporary directory in the cache before any site, `fakekey1` as the name in no output and no run log; JSON samples `wp-install--dry-run` and `--build` with the field, and one with a license. `cli_license_install.rs` (fake server): the uploaded zip has the key, no run log and no output has it, both temporary folders are gone. **Real WordPress** (`cli_wp_install_e2e.rs`, `APVM_E2E_SITES=1`): the stand-in of P4B installed and activated; `wp eval` prints the email and the key's length; `harness.sh reset` after.

**Docs:** `SKILL.md`, `references/sites.md`, `json.md`, `cli/README.md`, `AGENTS.md`.

**Done when:** a licensed build reaches a site, the key is in no output or log, and `apvm build`'s tests pass unchanged.

### P6 — napi

**Goal:** `license` in `build()` and `installBuild()`.

- `BuildOptions.license` and `JsInstallBuildOptions.license`: `string | null`, the name of a stored license (D14). Looked up in `APVM_LICENSES` (from `process.env`, as `js_inventory_override` does), else `~/.apvm/licenses.json`.
- One shared reader in a new `napi/src/license.rs`, used by `build()` and `installBuild()` (`BUILD_KEYS`, `OriginFields`). `WarmOptions.license`: `ts_type = "never"`, refused like `fromRepo`. The positional helpers (`buildFromPr`, …) pass `None`.
- `JsBuildOutput.license: string | null`. Refused values reject with `InvalidArg` and never quote what was given; `installBuild()` refuses before any site is reached: `run` calls `BuildPackageRequest::check_license(&apvm.registry, apvm.cache_dir())` first.
- Core marks a licensed package with `PluginPackage::holding_secret()`: the run log's `package …` line then has no SHA-256, and the output of `staging verify` is not shown, in the run log and the events (§3). It stays in `packages[].sha256` and in the message of `upload_corrupted`. A build without a license and `install()` log as before.
- `InstallBuildCall`'s `Debug` stays safe through P1.

**Tests:** Rust: a name, `null`, wrong types (an object with a key in it: not quoted), `warmCache`. `__tests__/setup.ts`: `APVM_LICENSES` to a temp file. `__tests__/license.test.ts`: the zip's file and name; second build `fromCache: true` with another license; errors without the key (message, `stack`, properties), also for `license: 'fakekey1'`; with `logDir`, the run log of a licensed `installBuild()` has no hash of the zip, that of an unlicensed one still has it; a worker's own `process.env`; progress events without the key. `sites-install-build.test.ts`: the message that lists all keys. `contracts.test.ts` if it lists options.

**Docs:** `napi/README.md` (options, result, how to store a license, the `sha256` note of §3, §1 on sites that already have a license), `AGENTS.md` (the napi tests' `APVM_LICENSES`). Never commit `index.js`, `index.d.ts` or `*.node`.

**Done when:** both calls deliver a licensed zip by name, `npm run typecheck` and `npm test` pass, and no test finds the key outside the zip and the store.

### P7 — Release 3.8.0

**Goal:** this plan's part of the one release phase, L-P3, which has the version, the check of the skill against the binary before the tag, and the release itself. It adds:

- **Release notes:** `apvm license`, `--license`, napi's `license`; the file name; what is not protected (§3); sites that already have a license (§1); `--uncommitted` leaves out `*-licensed-*.zip`; new public fields for Rust callers (§6).
- **By hand before the tag:** the prompt on Windows (Backspace too) and macOS; one real build and install of `wp-rocket` with a real license on a test site, by the user.
- **After it:** trim this plan to what outlives the release; close issue #1 (the user or the supervisor).

**Done when:** L-P3 is done with these points included.

## 5. Shared with install-build-limits

| Layer | Files both change |
|---|---|
| Core | `core/src/deploy.rs` (`BuildPackageRequest`, `build_request`, `log_line`, `install_build`; `error_code` by P1), `deploy/tests.rs`, `core/README.md` |
| CLI | `cli/src/commands/build.rs`, `build/json.rs`, `wp/install.rs`, `wp/install/build.rs`, their tests, `cli/tests/cli_json/wp.rs` |
| napi | `napi/src/sites_install_build.rs` (`BUILD_KEYS`, `JsInstallBuildOptions`, `read_install_build`) and tests, `types.rs`, `apvm.rs`, `error.rs` (`core_error_status`, by P1), `__tests__/sites-install-build.test.ts` |
| Docs | `cli/README.md`, `napi/README.md`, `SKILL.md`, `references/sites.md`, `AGENTS.md` |

- **Order:** L-P1 before P5A (both edit `BuildPackageRequest`, `build_request` and `log_line`), L-P2A before P4B, L-P2B before P6. Keep both additions, the limits first.
- **Parallel with all of that plan:** P1, P1B, P2A, P2B, P2C, P3, P4A. Small meetings only: P1 adds one line each to `error_code` and `core_error_status`; P2C changes the help of `--uncommitted` in `cli/src/commands/build.rs`; P3 adds a field in `build/json.rs`; P2C and P4A add to the docs.

## 6. Risks

| Risk | Mitigation |
|---|---|
| The key gets from a clone into a normal zip | D15, merged before a licensed zip can exist; tests in P2C, P3 and P4B |
| Moving the inventory's file code changes its behavior | P1B moves, it does not rewrite; its tests stay, six move along |
| The key reaches the cache | It is taken out of the request before the build starts; P3's search through every stored file; `to_source_artifacts` (D9) |
| The key is printed by a later change | No `Display`/`Serialize`, safe `Debug`; unknown names are not repeated (D16); the no-key searches in P4A, P4B, P5B and P6 cover text, JSON, logs and errors |
| Builds without a license change | `produce` hands them to the old code untouched; existing tests stay as they are |
| Rewriting damages a zip | Inspected before; P2B compares every entry; checked again by `wp install` and in the E2E tests |
| WP Rocket renames the file or changes the key's length | One constant, one rule; the build then still works, only the license is not picked up. Nothing in a build can detect this |
| Someone shares a licensed zip | Name, warning, `0600` |
| New public fields (`BuildRequest`, `BuildOutput`) break Rust callers that write them as literals | Same as `limits` and `from_repo` before; stated in the release notes |

## 7. Not verified

- WP Rocket's behavior is read from its source; only its functions for the license check were run, with stubs for WordPress and the server. No real key was used. Certain are the key's **length** and that only `a-z 0-9 _ -` survive on the way to its server; that no real key has another character is concluded from that.
- Whether reseller or RocketCDN accounts need anything beyond key and email. The source reads only these two from the file.
- The zip rewrite was tried on a made-up zip on Linux, not on a real WP Rocket build, nor on Windows or macOS.
- The hidden prompt on Windows and macOS; that `read_secure_line` ignores Backspace on Windows is read from the source of `console` 0.16.8. On Unix, a signal from elsewhere (SIGTERM, SIGHUP) at the prompt can leave the echo off; `stty sane` repairs it.

## 8. Later, if wanted

`apvm license edit`/`show`; a default license; managing licenses from Node.js, or passing the values there; licenses of other plugins (add an optional `plugin` field to the file); a random comment in `licence-data.php` against the SHA-256 guess of §3; the system keychain.

## 9. Open questions

None.
