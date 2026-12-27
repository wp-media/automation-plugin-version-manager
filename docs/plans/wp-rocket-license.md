# WP Rocket license in the delivered zip

Status: **released** in **3.8.0** (2026-12-27), with the [time limits for the build of an install](install-build-limits.md). The five assets match `checksums.txt`, and `apvm update` from 3.7.0 to 3.8.0 was tested, the refreshed skill included. Settles [#1](https://github.com/wp-media/automation-plugin-version-manager/issues/1). This file keeps the facts and decisions, what is protected and what not, the rules for later changes, the limits and what was not verified. The behavior is documented once, for users: CLI ([storing](../../crates/cli/README.md#license-command), [using](../../crates/cli/README.md#license-in-the-zip)), [napi](../../crates/napi/README.md#licenses), core ([builds](../../crates/core/README.md#licensed-builds), [store](../../crates/core/README.md#licenses)); what WP Rocket does with the file on a site in [sites.md](../../.claude/skills/apvm-cli/references/sites.md#apvm-wp-install--install-plugin-zips-and-apvm-builds). Paths are under `crates/`. Keys and emails here are fake.

## TL;DR

- **Store once:** `apvm license add reseller --email qa@example.test` asks for the key without showing it (scripts: `--key-stdin`). `reseller` is a name you choose. Also `license list` and `remove`; since 3.9.0 `edit`, `show` and `default`. File: `~/.apvm/licenses.json`, private (`0600`).
- **Use by name:** `apvm build wp-rocket pr:12 ./out --license reseller`, and the same option on `apvm wp install` and in Node.js (`license: 'reseller'`). Without it and without a [default license](license-edit-show-default.md) (3.9.0), everything is as in 3.7.0.
- **How:** WP Rocket is built and cached without a license, in a private folder. Only the copy handed to you gets the key, in a new zip `wp-rocket-<version>-licensed-<name>.zip` (`0600`). The part of apvm that builds and caches never receives the key.
- **The key is never printed**, not even masked, and never accepted as an argument.
- **A licensed zip lying in a clone** is left out of later `--repo … --uncommitted` builds, with a warning.

## 1. Facts behind the decisions

Read in wp-media/wp-rocket `540f2471` (2026-12-24):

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

### Alternatives, not taken

| Alternative | Why not |
|---|---|
| Write the file into the checkout before building | The key reaches composer, build scripts and fork code; it would need `--no-cache` and its own cache rules |
| Deliver as usual, then edit the zip in the output directory | The unlicensed zip exists there for a moment, and stays if the edit fails: easy to mistake for the licensed one |
| Only document `wp-config.php` constants | Works today, but is not what the issue asks for |

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | **Commands:** `apvm license add <NAME> [--email <EMAIL>] [--key-stdin] [--replace]`, `license list`, `license remove <NAME> [-y]`. Since 3.9.0 also `edit`, `show` and `default` ([license-edit-show-default](license-edit-show-default.md)) | Smallest set. The word is "license" everywhere except in WP Rocket's file name |
| D2 | **Name:** your own label, 1 to 64 of `a-z 0-9 . _ -`, starting with a letter or digit. Examples and docs use a speaking one (`reseller`); the help says that it is free to choose and changes nothing | As inventory ids. A name like `normal` reads as a type of license |
| D3 | **Key:** exactly 8 of `A-Z a-z 0-9 _ -`, kept as typed. **Email:** at most 254 characters; one `@`; before it 1 to 64 of `A-Za-z0-9._%+-`; after it at least two labels of `A-Za-z0-9-` separated by dots, none empty, none starting or ending with `-`. Surrounding spaces are trimmed | None of these characters is special in PHP. An address with `'` is refused with a clear message. Length and characters are WP Rocket's own rules (§1) and catch wrong pastes |
| D4 | **PHP:** the values are still written through an escaping function (`\` and `'`) | Second barrier if D3 is ever relaxed |
| D5 | **Asking for the key:** on a terminal, a prompt that shows nothing. With `--key-stdin`, one line from a pipe. Neither: refused, naming `--key-stdin`. There is no `--key` | An argument ends up in the shell history and in `ps`. `config set token` does take one; that is not copied |
| D6 | **Prompt:** on Unix `rustix::termios` (`cli/src/prompt/hidden.rs`), on Windows `console` 0.16's `Term::read_key` in a loop of our own (`edit_hidden`). Not `Term::read_secure_line`: on Unix it leaves echo and signals to the shell (after Ctrl-Z and `fg` bash showed the key, after Ctrl-C dash kept the echo off); on Windows 0.16.8 ignores Backspace | `std` cannot do it. `indicatif` already brings `console`, in this version |
| D7 | **Storage:** `~/.apvm/licenses.json`, or the path in `APVM_LICENSES`. Rules: [core](../../crates/core/README.md#licenses). A file others can read, a symbolic link or a broken file is **refused**, never repaired silently. Locking and replacing: the inventory's code, shared (`sites/src/private_file.rs`) | A secret. Refusing links also avoids a key landing in a dotfiles repository |
| D8 | **Only `wp-rocket`** accepts a license; others are refused before any network access. **Every source WP Rocket has works**, with `--no-cache` too. `--license` with `--warm-cache` is refused (nothing is delivered). A `licence-data.php` in the zip is always replaced; if the zip has none, one is added | |
| D9 | `to_source_artifacts()` and `to_source_artifacts_filtered()` return **nothing** for a licensed output. Storing that empty list fails with `at least one artifact is required`, so the docs say: check `output.license` first | "Never cached" also for library callers; a loud error is better than a stored key |
| D10 | **File name `wp-rocket-<version>-licensed-<name>.zip`, mode `0600`** (Unix). Inside the zip: `0644`, the time of the entry it replaces (else the zip default), placed last | You see from the name that it holds a key and whose. Two licenses do not overwrite each other, nor does a normal build (only one with a version chosen for it, such as `--ver 3.23.5-licensed-x`, could). WordPress uses the folder in the zip, not its name |
| D11 | **Fork PRs, `--repo` and `--from-repo` of others:** allowed once approved, as any build. No new question | Refusing would protect nothing: approved code runs as you and can already read the file (§3) |
| D12 | **What results show:** the license's name. `apvm build` also warns not to share the zip. Email only in `apvm license` output | |
| D13 | **`apvm uninstall`** keeps `~/.apvm`, licenses included, as it keeps the token. Its text does not change | Removing the last license deletes `licenses.json` |
| D14 | **Library:** the caller gives a `License` value; the core reads no default path. **napi takes a stored name only** | Same rule as config and inventory. One way in means one place where a key can come from |
| D15 | **`--uncommitted` leaves out licensed zips:** untracked files, and files newly added to the index, whose name matches `*-licensed-*.zip` or `.apvm-licensed-*.tmp` (any case, any folder). A committed one is built as committed, with a warning if it changed. One that appears while the changes are read refuses the build. One warning per file. The rule is wider than apvm's own names, so a copy such as `… (1).zip` is caught too | `apvm build` delivers to `.` by default, and WP Rocket's `.gitignore` has no `*.zip`: the next `--uncommitted` build of that clone would pack the key into a normal zip. A name is all there is to go by; a file left out by mistake is told |
| D16 | **An unknown license name is never repeated**, and refused arguments of `apvm license` or next to `--license` (since 3.9.0 also [`--no-license`](license-edit-show-default.md#3-decisions), D11) are not quoted, on stderr either. **With `--license`, a value that contains any stored key** (ASCII case ignored) **is refused** before anything is done or shown (`LicenseStore::get_unless_typed`). Also when a branch such as `features/x` contains the key `features`: real keys look random, and the error names the way out (the commit, a group instead of a site, another name). Compared as typed: a key in the working directory's path refuses nothing | It may be the key, typed in the wrong place |

## 3. Security: what this protects, and what not

**Protected:** the cache, build scripts, npm and composer (the key is not in the environment, the workspace or any argument), shell history, `ps`, text, `--json`, `--verbose`, `RUST_LOG` output, run logs, errors and Rust `Debug`.

**Not protected, on purpose:**

- Any program running as you can read `licenses.json`, **including approved fork code and the npm/composer scripts of any build**. File modes separate users, not programs. An encrypted file would need its own secret; the system keychain would need a large dependency and does not work on servers and CI.
- Whoever has the zip has the key. So do the administrators of the sites it is installed on, until WP Rocket deletes the file (§1).
- **A licensed zip in a clone** is left out by its name only (D15). It is packed if you rename it, unpack it there, or commit it.
- A key of 8 characters can be guessed from the zip's SHA-256 by someone who has the email and the same build. That hash appears in the CLI's error for an upload that arrived damaged (`upload_corrupted`), in napi's `installBuild()` report (`packages[].sha256`), and in events and a run log if you install the licensed zip later with `--zip`. Documented. The run log's `package` line and the output of `staging verify` (run log and events) of a licensed install leave it out (`PluginPackage::holding_secret()`).
- Windows has no `0600`: the file is as private as your profile folder, like `config.json` with the token.
- The key stays in memory until apvm exits; no wiping.

**Leftovers after a kill or Ctrl-C** (all readable only by you): `.licenses.json.*.tmp` next to `licenses.json`, with keys, until the next `license add`, `edit` or `remove` that changes something; `.apvm-licensed-*.tmp` in the output directory (a window of milliseconds, the key goes in last; D15 covers it); an `apvm-license-*` folder in the temporary directory, **without a key**, which no sweep removes; the private `apvm-deploy-*` folder of `wp install`, with the licensed zip, removed by a later install after 24 h on Unix, but on Windows only by hand; the staging folder on the site (`0700`, the plugin files' owner's), also with the zip, removed by a later install after 24 h. The sweeps are those of every install (`core/src/deploy/private_dir.rs`, `sites/src/remote/staging.rs`).

## 4. Rules for later changes

- **The key goes into the zip last.** `BuildCommand::produce` takes the license out of the request before anything else runs; `Stage::deliver` and `embed` are not async: nothing may be awaited once a file is delivered ([build-cancel-and-hardening §2](build-cancel-and-hardening.md#2-rules-for-later-changes)). Accepted: a build stopped at its limit between building and delivering loses its cache write too.
- **Never into the cache directory,** not even as output: after the loss of the database `ArtifactStore::repair` would take the licensed zip for a cached build. Real paths are compared, with the cache off too.
- **One zip per licensed build:** with several, a failure could leave half of them delivered. A plugin with variants needs a rule for that first.
- **One place for the names** (`core/src/license/names.rs`): what writes a licensed zip and what leaves it out of a build must not drift apart.
- **`embed` copies entries raw,** as many bytes as the zip's directory claims, so it checks that an entry's data ends before the next one.
- **Every front end calls `BuildPackageRequest::check_license` itself** before it reaches a site: the CLI and napi do not go through `Apvm::install_build`.
- **A new option that takes text** next to `--license` belongs in the command's `typed()` list (napi: `StoredLicense::beside`), or a key typed there is shown (D16).
- **Never pass on a message that quotes input:** serde's (license file) and clap's (`cli/src/usage.rs`) do.
- **`private_file` has no `From` into the inventory's error,** on purpose: a plain `?` would turn the error of any private file into an inventory error.
- **The store's lock is never held while a user is asked something;** `add`, `update_unchanged` and `remove_unchanged` check again under it.

## 5. Remaining risks

| Risk | Mitigation |
|---|---|
| The key is printed by a later change | No `Display`/`Serialize`, safe `Debug`; the no-key searches in the tests of the CLI and napi cover text, JSON, logs and errors |
| WP Rocket renames the file or changes the key's length | One constant, one rule; the build then still works, only the license is not picked up. Nothing in a build can detect this |
| Someone shares a licensed zip | Name, warning, `0600` |
| New public fields (`BuildRequest`, `BuildOutput`) break Rust callers that write them as literals | Same as `limits` and `from_repo` before; release note |

## 6. Not verified

- WP Rocket's behavior is read from its source; only its functions for the license check were run, with stubs for WordPress and the server. The tests use no real key. Certain are the key's **length** and that only `a-z 0-9 _ -` survive on the way to its server; that no real key has another character is concluded from that.
- Whether reseller or RocketCDN accounts need anything beyond key and email. The source reads only these two from the file.
- A licensed build of the real WP Rocket by an automated test: they use a stand-in.
- The hidden prompt on Windows by an automated test: only its line editing (`edit_hidden`) has one. On Unix, a signal from elsewhere (SIGTERM, SIGHUP) at the prompt can leave the echo off; `stty sane` repairs it.

## 7. Later, if wanted

Managing licenses from Node.js, or passing the values there; licenses of other plugins (add an optional `plugin` field to the file); a random comment in `licence-data.php` against the SHA-256 guess of §3; the system keychain. Done in 3.9.0: changing and showing a license, and a default ([license-edit-show-default](license-edit-show-default.md); what is left of that is in [its §8](license-edit-show-default.md#8-later-if-wanted)).

## 8. Phases

Done: P1 (`License`, WP Rocket's file, the names), P1B (the inventory's private file handling, shared), P2A (the store), P2B (`embed`), P2C (`--uncommitted` leaves out licensed zips), P3 (licensed builds), P4A (`apvm license`), P4B (`apvm build --license`), P5A and P5B (licensed installs in core and CLI), P6 (napi). P7, the release: P3 of [install-build-limits](install-build-limits.md#p3--release-380).
