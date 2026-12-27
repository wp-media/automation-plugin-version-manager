# `apvm license edit`, `show`, and a default license

Status: **planned** for **3.9.0**, released together with [replace-chrono](replace-chrono.md) (P7 here is the release of both). Builds on [wp-rocket-license](wp-rocket-license.md) ("WL"; its D1–D16, §3 and §4 stay in force but for the changes in §3 below). Paths are under `crates/`. Keys and emails here are fake.

## TL;DR

- **`apvm license edit reseller --email new@example.test`** changes email, name (`--name`) or key (`--new-key` asks for it without showing it; scripts: `--key-stdin`), without typing the rest again.
- **`apvm license show reseller`**: name, email, whether it is the default, the file. Never the key.
- **`apvm license default reseller`**: from then on `apvm build wp-rocket pr:12` puts it into the zip without `--license`. `apvm license default` shows it, `--unset` clears it, `--no-license` leaves it out of one build.
- **The default counts only in `apvm build`, and only when stdin, stdout and stderr are all terminals, without `--json`.** Without a terminal it is never used. A script you start by hand in a terminal may use it: put `--no-license` in it. `apvm wp install` and Node.js never use it. Where a default is set but not used, the CLI says so in one line.
- **Without a default, builds and installs are as in 3.8.0** (small exceptions: D22), and `licenses.json` is not read for it. The default is a small file of its own beside it, so 3.8.0 (also as a Node.js package on the same machine) goes on working with the same licenses.

## 1. Facts behind the decisions

| Fact | Where / how checked |
|---|---|
| 3.8.0 refuses `licenses.json` with an extra field: `is not valid (line 1, column 22): fix it, or delete it and add the licenses again`, `--license` and `list` alike. With `"version": 2`: `was written by a newer apvm (version 2): update apvm` | run with the released 3.8.0 (checksum verified); `Document`, `parse` in `core/src/license/store.rs` |
| 3.8.0 ignores a file `licenses.json.default` next to it: `list`, `add`, `remove` work; it is still there after 3.8.0 removed every license | same run |
| `config.json`: unknown keys are ignored on read but **dropped by the next `apvm config set`** | same run; `RawConfigFile` in `config/src/config.rs` |
| The CLI and the npm package read the same `~/.apvm/licenses.json`, in versions updated apart | WL D7, D14; `napi/src/license.rs` |
| Without `--license` 3.8.0 reads no license file; a broken one stops nothing | `SourceArgs::stored_license`; test `the_license_file_is_read_only_for_a_license` |
| Installing a license over a site that has **its own** one of another email: same version → the site is **unlicensed** until its settings are saved; new version → **the new license takes over** | WL §1; `references/sites.md` |
| A fresh `wp install` asks no question | `cli/src/commands/wp/lifecycle/confirm.rs` (`Reason`) |
| `prompt::on_terminal()` checks stdin and stderr only: the rule for the key's prompt. With `out=$(apvm build …)` or `… \| tee` typed in a terminal, both are terminals, stdout is not. `make`, `npm run`, a script started by hand and agents with a pseudo-terminal can have all three | `cli/src/prompt.rs` |
| A bool option given a value quotes it: `unexpected value 'SECRETx' for '--no-cache' found`; next to `--license` it is `'…'` | run with 3.8.0; `cli/src/usage.rs` |
| `build … develop –no-license` (a pasted long dash) is accepted: the word becomes `[OUTPUT]`. The same with `–license` is refused | run with 3.8.0; `usage::is_license_option` |
| What starts with dashes and `license` is matched **by prefix, for every command**: `list --licensefoo` gives `unexpected argument found` without the quote; `list --license` keeps it, thanks to `quotes_no_value` | run with 3.8.0; `is_option_word` in `cli/src/usage.rs` |
| The remedy of `LicenseError::Exists` is `pass --replace to replace it` | `command_remedy` in `cli/src/commands/inventory.rs` |
| The temp files of `private_file` are recognized by the exact name of their target, so `licenses.json`'s cleanup does not see those of `licenses.json.default` | `is_temp_name` in `sites/src/private_file.rs` |

### Alternatives, not taken

| Alternative | Why not |
|---|---|
| Default as a field in `licenses.json` | 3.8.0 then refuses the whole file, also for `license: 'reseller'` in Node.js. And a plain build would have to read the keys, and decide what a broken file means, to learn that there is no default |
| `apvm config set license reseller` | 3.8.0's `config set` drops it; `APVM_LICENSES` would no longer isolate it; the name and what it names could be in unrelated files; `config set` prints what is typed, which may be the key |
| `APVM_LICENSE=<name>` in the environment | Reaches every script and program silently: the opposite of what is wanted |
| `--license` without a value means the default | Must still be typed each time; `--license develop` would become ambiguous |
| The default applies everywhere, with a warning | A script that uploads `out/*.zip` then uploads the key; a warning in a log protects nobody |
| Ask `[Y/n]` each time | Asked at every build, it is answered by reflex and tells nothing that T1 does not; and a build one walks away from would wait for the answer |
| `edit` asks for every value (Enter keeps) | Two ways to do one thing, and no script can use it. The options are the pattern of `server edit` |
| `license edit --default` | One command for the default is enough |

## 2. Commands

```text
apvm license edit <NAME> <OPTION>…      # at least one of:
     --email <EMAIL>  --name <NEW_NAME>  --new-key  --key-stdin
apvm license show <NAME>
apvm license default                    # show it
apvm license default <NAME>             # set it
apvm license default --unset            # clear it
apvm build … --no-license               # also accepted by: apvm wp install <PLUGIN> <GIT_REF>
```

What `apvm build` does (first row that fits; "takes a license" = only `wp-rocket`):

| Given | License in the zip | Told |
|---|---|---|
| `--license X` | X, as in 3.8.0, whatever the default | as in 3.8.0 |
| `--no-license` | none | nothing |
| `--warm-cache`, or a plugin that takes no license, or an unknown one | none | nothing |
| no default set | none | nothing |
| default set, `--json` | none | T2a |
| default set, stdin, stdout or stderr is no terminal | none | T2b |
| default set, all three are terminals | the default; every refusal of `--license` holds too | T1, then as with `--license` |

`apvm wp install <PLUGIN> <GIT_REF>`: `--license X` as in 3.8.0; else none, and if a default is set and the plugin takes one, T4.

| | Kind (`--json` notice) | Text on stderr |
|---|---|---|
| T1 | – (never with `--json`) | `Note: No --license given: the default license 'reseller' is used; --no-license leaves it out.` |
| T1b | – (never with `--json`) | `Note: No --license given: the default license is to be used; --no-license builds without one.` (before the error, when the default cannot be found) |
| T2a | `default_license_not_used` | `Note: The default license is not used with --json: pass --license <NAME> to put one into the zip, or --no-license.` |
| T2b | as T2a, but never with `--json` | `Note: The default license is used only when stdin, stdout and stderr are all terminals: pass --license <NAME> to put one into the zip, or --no-license.` |
| T3 | `default_license_unusable` | `warn: the default license cannot be used: <error>` (`license list`, `show`, `edit`, `remove`) |
| T3b | `default_license_unusable` | `warn: the default license was not stored any more, so there is none now` (`license add`, `edit`, `remove`, once they dropped it: D9) |
| T4 | `default_license_not_used` (in the report's `warnings`) | `warn: the default license is not used for installs: pass --license <NAME> to put one on the sites, or --no-license` |

## 3. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | **The default applies in `apvm build` only, never in `apvm wp install`.** The install says so (T4) | An install can silently replace, or switch off, the license a site has (§1), on a whole group, asks nothing when WP Rocket is new there, and cannot be undone by deleting a file. A name typed once per install is a small price. Can be added later without breaking anything; the reverse not |
| D2 | **Only when stdin, stdout and stderr are all terminals, and never with `--json`.** A check of its own; `prompt::on_terminal()` stays as it is for its other callers | The default saves *typing*. `out=$(apvm build …)` and `\| tee` show that a program takes the output, `--json` is for programs; such callers write `--license` once. Fails safe: the zip has no key, its usual name, and T2 says why. Not covered: what inherits all three terminals (R1) |
| D3 | **All sources:** forks, `--repo`, `--uncommitted`, `--from-repo`, `--no-cache`, as with `--license` | WL D11 holds: the build never gets the key, and approved code could read `licenses.json` anyway. T1 and the header `License: reseller` come **before** the question about untrusted code, so its answer is given knowingly |
| D4 | **`--warm-cache`: the default is ignored, silently.** `--license` stays refused there | Nothing is delivered; warming must not start to fail because a default is set |
| D5 | **Opting out: `--no-license`,** conflicts with `--license`, accepted by every plugin and with `--warm-cache`; in `wp install` it needs `<PLUGIN>`, as every build option | It is always true, so a release script can always pass it. No environment variable |
| D6 | **Stored in `<license file>.default`** (`~/.apvm/licenses.json.default`): `{"version": 1, "name": "reseller"}`, pretty-printed as `licenses.json`. Same rules as the license file (`0600`, owner, no link, 1 MiB, atomic, unknown fields refused, a newer version recognized first), same lock (`licenses.json.lock`) | §1. The path follows `APVM_LICENSES`, so tests and containers isolate it without a new variable |
| D7 | **A default is set only to a stored license** and is a name, not a copy: `edit` and `add --replace` of that license change what the default gives. **Rename: the default follows. Remove: the default is cleared, and told.** `add` never makes a license the default, also not when a name left over in the file fits | Nothing may become the default without `license default` |
| D8 | **Where the default counts, a problem refuses the build** (exit 1, before any work): default file broken, not private or not readable (its folder included), license gone, `licenses.json` unusable, a typed value that holds a stored key. **Where it does not count** (T2, T4) only whether something is at the default's path is looked at, so nothing about licenses can stop a program | At the terminal the user expects a licensed zip and learns it before minutes of building; T1/T1b names the way out. Never silently without a license. For plugins without a license nothing is looked at |
| D9 | **A default that names no stored license** is never repeated in a message (WL D16); the next change of the licenses drops it, and says so (T3b) | It can only come from 3.8.0's `license remove`, a crash or a hand edit |
| D10 | **WL D16 with the default:** the same check (`LicenseStore::get_unless_typed`) over the same `typed()` lists. Where the default does not count, and with `--no-license`, `licenses.json` is not read, so a key typed as another value shows as in 3.8.0 | One path: the default only supplies the *name*, all after that is the code of `--license` |
| D11 | **`--no-license` is protected like `--license`, by the same rule:** any argument that starts with dashes and `license`, `licence`, `no-license` or `no-licence` (prefix, any case, any dash, every command). clap's refusals next to it quote nothing typed (`'…'` for `--no-license=SECRETx`); `list --no-license` keeps its quote (`quotes_no_value`), a misspelling such as `--no-licence` or `--no-license-foo` loses it, as `--licensefoo` today. As a value of `build` or `wp install` it is refused (exit 2) | One rule instead of two. The last part is a security rule: a pasted `–no-license` would become `[OUTPUT]` and the default would apply |
| D12 | **`edit`: key only by `--new-key` (prompt) or `--key-stdin`** (one line from a pipe; on a terminal it asks, as in `add`). Not `--key`: next to `server edit --key <PATH>` it invites a value | WL D5 |
| D13 | **`edit` checks all it can before it asks for the key:** new name and email (shape), the file, the license, a taken new name. Then writes only if the license is still exactly the one it started from, under the lock; else `inventory_changed` | WL §4 (no lock during a question); same rule as `remove` |
| D14 | **No option given: exit 2** (clap group, as `server edit`). **Same values: exit 0**, `License 'reseller' is unchanged.`, nothing written | Pattern of `server edit` |
| D15 | **Renaming onto another license is refused,** `--replace` does not exist here: `a license named 'agency' exists already: choose another name, or remove that one first` | Two licenses would become one by a typo |
| D16 | **`add --replace` stays** as it is: it sets everything at once | Compatibility |
| D17 | **`edit --name` is refused when it holds any stored key** (`KeyTyped`, unrepeated), the email is not searched | Names are shown everywhere. An email with a key in it cannot come from a slip: a key has no `@` (`License::new`) |
| D18 | **`show` prints name, email, `key  stored, never shown`, default yes/no, file.** Over `list` it adds: one license by name with an exit status for scripts, and the default. Replaces "No `show`" of WL D1 | The user asked for it. No length, no first characters, no hash of the key |
| D19 | **`list` text is byte for byte as in 3.8.0 without a default;** with one, a line `Default: reseller` before `File:`. A default that cannot be used is a warning (T3), never an error, in `list`, `show`, `edit` and `remove`; what they cannot tell is `null`, not `false` | They are the commands one looks and repairs with |
| D20 | **Node.js and the Rust library: no default, no API for edit/show/default in Node.js.** The Rust `LicenseStore` gets the methods; its docs say that a front end must decide and tell | WL D14: nothing becomes licensed silently for a caller. Managing licenses stays the CLI's |
| D21 | **A default stays unknown to `apvm config`.** A license may itself be called `default` (`apvm license default default`): the name is an argument, never a sub-command | It is no setting of `config.json` |
| D22 | **What differs from 3.8.0 without a default:** `--json` of `license list` and `remove` has one more field; a value of `build`/`wp install` that starts like `–no-license` is refused, and errors next to such a word quote nothing (D11); the text of `KeyTyped` names `edit` too; on a terminal, `apvm build wp-rocket` is refused when the folder of the license file cannot be read (D8) | All needed by the above, none touches a normal build |

**Changes to WL:** D1 (`show`, `edit`, `default`), its TL;DR ("Without it, everything is as in 3.7.0": now "without it and without a default"), §7 (three entries done). All else holds.

**For the user to hear:** D1 (installs still need `--license`), D2 (terminal only, and scripts started by hand need `--no-license`), D6 (a second small file).

### Results

Text (stdout), `--json` documents (all additive; every one has `schema: 1`):

| Command | Text | JSON |
|---|---|---|
| `edit` | `Updated license 'reseller': email, key.` Renamed: `Updated license 'agency' (was 'reseller'): name.` and, if it is the default, a second line `It stays the default license.` Same values: `License 'reseller' is unchanged.` | `{license: {name, email}, changed: ["name", "email", "key"], default: bool\|null}`; `changed` in this order, `[]` for none |
| `show` | see below | `{file, license: {name, email}, default: bool\|null}` |
| `list` | D19 | `{file, licenses: […], default: "reseller"\|null}` |
| `remove` | default: `Removed license 'reseller'. It was the default license; there is none now.` Question then: `Remove license 'reseller' (qa@example.test), the default license?` | `{removed: {name, email}, was_default: bool\|null}` |
| `default` | `Default license: 'reseller' (qa@example.test)` or `No default license. Set one: apvm license default <NAME>` | `{default: {name, email}\|null}`; none: the hint as `hint` notice |
| `default <NAME>` | `'reseller' (qa@example.test) is now the default license.` / `… is the default license already.`; if now, followed by the paragraph E | `{default: {name, email}, changed: bool}`, E as `hint` |
| `default --unset` | `There is no default license now.` / `There was no default license.` | `{default: null, changed: bool}` |

`null`: the default file cannot be used, told by T3; in text `show` then has `default  unknown`. A default that is only not stored any more gives `false` (`list`: `null`) with T3b or, where nothing is written, T3.

```text
License 'reseller'
  email    qa@example.test
  key      stored, never shown
  default  no
  file     /home/me/.apvm/licenses.json
```

E: `On a terminal, apvm build wp-rocket now puts it into the zip unless you pass --license or --no-license. That zip holds the key: do not share it. A script you start by hand in a terminal may use it too: put --no-license in it. Without a terminal, with --json, in apvm wp install and in Node.js it is never used.`

New errors (`invalid_input`, exit 1):

- `LicenseError::DefaultNotStored { known }`: `the default license is not stored any more (stored: agency, reseller): set one with 'apvm license default <NAME>', or clear it with 'apvm license default --unset'` (`stored_text(known)` in the parentheses, so `none is stored; …` works too).
- A default file that is not valid: `license file '….default' is not valid (line 1, column 5): set the default again with 'apvm license default <NAME>', or clear it with 'apvm license default --unset'`.

`KeyTyped` now says `… and its key only to 'apvm license add' or 'apvm license edit'. …`; `NotFound` and `Exists` keep their texts.

## 4. Security

**Who could get a key without having asked for it, and what stops it:**

| Case | Answer |
|---|---|
| A CI job, cron job, service, agent or script without a terminal; anything that captures or pipes the output, or uses `--json` | D2: no key, usual file name, T2 |
| A script started by hand, `make`, `npm run`, an agent with a pseudo-terminal | **May get it** when all three streams are the terminal: R1 |
| Someone builds by hand and sends the zip to a customer | T1 before the build, `License:` in header and summary, the 3.8.0 warning after it, `-licensed-reseller` in the name, `0600`. Remaining risk R2 |
| An install over a client's own license | D1 |
| `--zip` of an old licensed zip | Unchanged: the zip is what it is. A default never adds anything to a `--zip` |
| `wp install --dry-run` | D1: nothing; T4 is told there too |
| Fork code, `--from-repo`, `--uncommitted` | D3. The zip in a clone: WL D15 |
| The cache | WL "never into the cache" is untouched: the same code runs |
| A Node.js caller | D20, pinned by a test (P6) |
| A key typed as default, new name or next to a build with a default | `NotFound` unrepeated; D17; D10 |
| Someone else writes the default file | Needs your rights (`0600`, owner checked); could only choose among your own licenses |

`licenses.json.default` holds no secret, but a name; it gets the strict rules because it decides where a key goes.

## 5. Risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | What inherits the whole terminal (a script started by hand, `make`, `npm run`, an agent or CI job with a pseudo-terminal) delivers a licensed zip under another name | Only once a default is set on that machine; T1 and the warning are then on that terminal; paragraph E, README, skill and release notes say: put `--no-license` into scripts. Capturing, piping or `--json` switches the default off (D2). A script that expects the usual name breaks rather than uploading the key; one with `*.zip` does not |
| R2 | Someone gets used to the default and shares a zip | Table above; `apvm license default --unset` |
| R3 | "I set a default and it is not used" (`\| tee`, `> file`, `--json`, installs) | T2 and T4 say it each time, with the option to pass |
| R4 | Two files drift apart | One lock for both; the order of writes in P2; a default that names nothing is refused loudly (D8), never guessed |
| R5 | A change of `LicenseStore::edit` breaks what WL audited | Its tests stay unchanged; P1 and P2 are core only and small |
| R6 | 3.8.0 removes the default license, and later someone adds one of the same name with 3.8.0: the old choice is alive again | T1 shows it. 3.9.0's own `add` drops it (D7, T3b) |
| R7 | Collision with replace-chrono | Its files: `storage`, `core/src/maintenance.rs`, `cli/src/update_check.rs`, `cli/src/commands/cache*`, `napi/src/cache*`, `Cargo.toml`/`Cargo.lock`, dependency tables of the READMEs. This plan touches none of them before P7 and adds no dependency. Shared are only README files, in other sections. At most three workers for **both** plans |

## 6. Stack

Rust 1.97 (edition 2024), clap 4.6.10 (derive), serde/serde_json 1, thiserror 2, `apvm_sites::private_file`; tests with tempfile and the pseudo-terminal of `cli/tests/common/terminal.rs`. No new dependency, no version change.

## 7. Phases

| Phase | Depends on | Parallel with | Effort | Difficulty |
|---|---|---|---|---|
| P1 store: change a license | – | – | XS | easy |
| P2 store: the default | P1 | P3 | M | medium |
| P3 `license edit`, `show` | P1 | P2, P4, P6 | S | easy |
| P4 `apvm build` uses the default, `--no-license`, `wp install` tells | P2 | P3, P6 | M | medium |
| P5 `license default`, and the default in the other `license` commands | P2–P4 | P6 | S | easy |
| P6 Node.js: proof and docs | P2 | P3–P5 | XS | easy |
| P7 release 3.9.0 | all, and replace-chrono | – | S | medium |

P1–P6 can run beside all of replace-chrono. P5 comes after P4, so that no merged state tells users of a default that nothing uses.

**Shared files:** whoever merges second merges develop first and repeats the suite. P2 and P3: `core/src/license.rs`. P3 and P4: `cli/src/usage.rs`, AGENTS.md, `SKILL.md`, `references/json.md`, `cli/README.md` (other sections). P3 and P6: `__tests__/license.test.ts`. The other parallel pairs share none.

For every phase: fake keys only, `APVM_CACHE_DIR`, `APVM_INVENTORY`, `APVM_LICENSES` on every run (`Sandbox` sets them); the validation suite of AGENTS.md. Existing tests stay unchanged unless named here; struct literals in them that need a new field (`View`, `SourceArgs`) are no change. Each refusal test also searches the output for the key (`common::key::assert_no_key`).

### P1. Store: change a license

**Goal:** `LicenseStore` can replace one license by another value, also under another name. **Files:** `core/src/license/store.rs`, `store/tests.rs`, `core/README.md` (Licenses).

```rust
/// Puts `new` in the place of `old`, only while `old` is stored exactly so …
/// Returns whether it did; if not, `old` is gone or was changed.
/// Errors: `Exists` when another license has `new`'s name; those of `add`.
pub fn update_unchanged(&self, old: &License, new: License) -> Result<bool, LicenseError>
```

- Look without the lock first, as `remove_at` does (nothing is created when `old` is not stored), then `edit` with the same look again. `old` missing → `Ok(false)` before `Exists` is considered.
- `new` of the same name replaces in place; `save` sorts.

**Tests:** email, key, name changed, alone and together; `Exists` leaves the file as it was; `old` changed or removed → `false`, file unchanged, no lock file made when there was none; changed between the look and the lock (as `a_license_replaced_while_the_lock_is_awaited_stays`); other licenses untouched.

**Done:** suite green, README shows the method.

### P2. Store: the default

**Goal:** the store knows a default license and keeps it right through every change. **Files:** `core/src/license/store.rs`, new `core/src/license/store/default.rs` and its tests, `core/src/license.rs` (variant, placeholder), `core/src/projects/registry.rs`, `core/README.md`.

```rust
/// The default license; `None` only when nothing is at the default's path.
/// Errors: `File` (either file refused), `DefaultNotStored`, `Io` (also an unreadable folder).
pub fn default_license(&self) -> Result<Option<License>, LicenseError>
/// Whether something is at the default's path; `false` when that cannot be told.
/// Only for telling that a default is not used, never to decide that there is none.
pub fn has_default(&self) -> bool                       // symlink_metadata(..).is_ok()
/// Makes the stored license `name` the default. Whether that changed anything.
pub fn set_default(&self, name: &str) -> Result<bool, LicenseError>
/// Deletes the default's file, whatever it says. Whether there was one.
pub fn clear_default(&self) -> Result<bool, LicenseError>
/// (ProjectRegistry) Whether the project's plugin takes a license; `false` for an unknown one. No I/O.
pub fn takes_license(&self, project: &str) -> bool
```

- **Path:** the license file's name + `.default` (constant `DEFAULT_SUFFIX`), `with_file_name`; call `private_file::check_path` first, as `open` does.
- **`takes_license`** asks the builder's `license_file` with a private placeholder license (`License::placeholder()`, `pub(crate)`, no real values): one source of truth, no second list.
- **Reading** goes through the same `read` as `licenses.json` (mode, owner, link, size), so give `read`, `refused`, `io_error` and the write part of `save` the path as a parameter. Parse like `parse`: BOM, `VersionOnly` first, `deny_unknown_fields`, `License::check_name`; position only in errors, never content.
- **Loading for a change** (`edit`, under the lock): the default counts only if it names a stored license, else it is treated as none (D7, D9) and its file goes with the change. A default file that cannot be read or parsed is left alone by `add`, `remove`, `update_unchanged`.
- **After the change:** removed license was the default → none; `update_unchanged` renamed it → the new name.
- **Order of writes:** the default file first, then `licenses.json`; if the second fails, put the old default back (best effort) and return the error. A crash in between leaves a default that names nothing (refused, D8) or none: never another license. `set_default` and `clear_default` do not write `licenses.json`; all others write it as today.
- **`set_default`, in this order:** `check_writable` (`licenses.json` is a regular, private, valid file of one's own; if missing, no folder of another user) → the name is stored, else `NotFound`, unrepeated, nothing created → `check_target` of the default's path (no link, no folder) → an existing default file is private and one's own (`Access::refusal`, `Purpose::Change`) → lock → the last three again → the same name already: `false`; any other or invalid content is replaced.
- **`clear_default`, in this order,** never reading `licenses.json`, so it works when that is broken, not private or missing: `check_target` of the default's path → nothing there: `Ok(false)`, nothing created → its file is private and one's own (as above) → `Access::foreign_folder` finds none (else `sudo` would leave a lock file of root's in the user's folder) → lock (`licenses.json.lock`) → the file checks again → delete. The content is not read. An own file with mode 0644 is refused by both, with the usual `chmod 600`.
- Delete leftovers of both files (`private_file::remove_leftovers` twice; `clear_default` only the default's).
- A reader between the two writes of a rename can see `DefaultNotStored` once: documented, not locked against.
- `LicenseError` is `non_exhaustive`: the variant is additive; `code()` gives `invalid_input` by its `_` arm.

**Tests:** set/read/clear; set twice → `false`; exact bytes of the file and `0600`; `licenses.json` byte-identical after `set_default`; rename and `add(…, true)` keep it, remove clears it, removing the last license leaves only the lock file; leftover name: refused by `default_license`, not repeated (use the key as the name), dropped by `add` of that name and by any other change; broken/newer/unknown field/BOM/too large/0644/link/folder, each for reading, set and clear; a folder without access → `default_license` is `Io`, `has_default` `false`; a broken default does not stop `add`, `remove`, `update_unchanged`, `list`, and stays; `clear_default` with `licenses.json` broken, 0644, a link, missing; `set_default` with each → refused, nothing written; foreign owner of either file and foreign folder (fake `Access`): refused before a lock file is made; failing second write restores the old default (an `Access` that counts its calls and refuses the last one); `set_default` against a concurrent remove; 3.8.0's format test (`a_license_comes_back_as_it_was_stored`) unchanged; `takes_license` for every registered project and an unknown one.

**Done:** suite green; `list`, `get`, `add`, `remove` of a store without a default touch no new file (test on the folder's entries).

### P3. `apvm license edit` and `show`

**Goal:** both commands as in §2 and §3, without anything about the default yet: `show` without its `default` row and field, `edit` without `default` (P5 adds them; nothing is released in between). **Files:** `cli/src/commands/license.rs` (move the two actions to `license/edit.rs` if it would pass about 450 lines), `license/{input,json,tests}.rs`, `cli/tests/cli_license.rs`, `cli/tests/cli_json/license.rs` + samples, `cli/src/usage.rs` (tests only), docs; for the text of `KeyTyped`: `core/src/license.rs`, `core/src/license/tests.rs`, sample `build--license-key-typed.json`, `__tests__/license.test.ts` (these three pin the old text: say so in the commit).

- `EditArgs`: `name`; `--email <EMAIL>`, `--name <NEW_NAME>` (**no value parsers**: clap would quote), `--new-key`, `--key-stdin`; `ArgGroup` `change`, required, multiple; `override_usage = "apvm license edit <NAME> <OPTION>…"`. The option's field is `new_name` with `long = "name"`.
- Help: command `Change a stored license: its email, its key or its name`; `--name` `A new name of your own choice; what it is the name of stays the same`; `--new-key` `Ask for a new key, without showing it`; `--key-stdin` `Read the new key from stdin, as one line, for scripts (a terminal is asked instead)`; `show`: `Show a stored license, without its key`.
- Order in `edit`: `check_name`/`check_email` of the new values → `check_writable` → `get_unless_typed(name, [("--name", new_name)])` → new name taken → key (`input::key(args.key_stdin, …)` when `--new-key` or `--key-stdin`) → `License::new` → equal to the old one: unchanged, nothing written → `update_unchanged`; `false` → `Failure::Changed("license 'reseller' changed meanwhile; nothing was changed: run the command again")`.
- A taken new name, before and under the lock, is `Failure::Usage` with the text of D15, not `Exists` (its remedy names `--replace`).
- `changed` is computed from old and new; text with `field_table::names_line`.

**Tests** (scripted `Input`, as the existing ones): each option alone and all together; the order above (nothing asked when something can be refused before); no option → exit 2; unchanged writes nothing (file's inode or mtime); email or key not valid; the old name is unknown, or the key typed as `<NAME>`, `--name`, `--email`; license changed during the question; nobody to ask; `--key-stdin` with two lines; rename onto another, onto itself; a license called `default`. On the pseudo-terminal: `edit reseller --new-key` shows no key. `usage.rs`: `license edit reseller --key SECRETx`, `… --new-key=SECRETx`, `license show SECRETx x` quote nothing. Samples: `license-edit`, `--unchanged`, `--refused` (taken name), `license-show`, `--unknown`.

**Docs in the phase:** `cli/README.md` (License Command), `SKILL.md` (table and text of `apvm license`, error table), `references/json.md` (license), AGENTS.md (sub-commands `edit`, `show`; flags `--name`, `--new-key`), WL D1 (`show`).

**Done:** both commands work with and without `--json`; all samples; suite green.

### P4. `apvm build` uses the default

**Goal:** the table of §2. No command can set a default yet: the tests do it with `apvm_core::LicenseStore::set_default`. **Files:** `cli/src/commands/build.rs` (argument, `View`, calls), new `cli/src/commands/build/default_license.rs`, `build/json.rs`, `cli/src/prompt.rs` (`on_terminal` → `pub(crate)`, unchanged otherwise), `cli/src/usage.rs`, `cli/src/commands/wp/install.rs`, tests, `cli/tests/common/terminal.rs`, docs.

1. `SourceArgs::no_license` (`--no-license`, `conflicts_with = "license"`): `Leave the default license out of the zip`. In `SourceArgs::typed()` it is ignored by name. In `InstallArgs`: `mut_arg("no_license", |arg| arg.requires("plugin").help(…))`, its help: `With <PLUGIN>: say nothing about the default license, which installs never use`.
2. `default_license.rs`: `fn all_terminals() -> bool` (`prompt::on_terminal()` and stdout), and pure `fn use_of(args: &BuildArgs, takes_license: bool, json: bool, all_terminals: bool) -> DefaultUse` with `Never`, `NotWithJson` (T2a), `NoTerminal` (T2b), `Counts`; the rows of §2 in their order (`--json` before the terminals), but for "no default set", which needs the file.
3. `BuildArgs::run` gets the terminals from `View` (new field `all_terminals`, set by `execute` and `BuildArgs::reply` and passed to `json::reply`; tests set it); `--json` is `View::notes`. First thing in `run`: `Counts` → **`default_license()` itself, not `has_default()`:** `Ok(None)` → no license, nothing told; `Ok(Some)` → T1, then `license::stored(its name, typed, file)`, i.e. the path of `--license` from there; `Err` → T1b, then the error. `NotWithJson`, `NoTerminal` → T2a, T2b if `has_default()`. T2 through `view.tell("Note", "default_license_not_used", …)`, so the document has it, also that of a failed build; T1 and T1b with `status::print_line`: they have no document.
4. `usage.rs`: `is_option_word` accepts, after the dashes, `license`/`licence`, or `no` + one of `DASHES` or more + `license`/`licence`; prefix and any case as today (D11). `quotes_no_value` knows both `--license` and `--no-license`. `license_as_a_value` says for a value of the second kind: `a value starts with a dash and 'no-license': the option is '--no-license', with two plain hyphens and before any '--'`; the text for `–license` stays.
5. Long help of `--license` in `build`, one more sentence: `Without it, a default license is used when stdin, stdout and stderr are all terminals.` In `wp install`: `A default license is never used here.`
6. `wp install`: T4 as a `RunWarning` in `InstallArgs::prepare`, exactly like `ignored_version` (warned, and in the report's `warnings`), when the build has neither option, the plugin takes a license and `has_default()`. `BuildContext::licenses` has the path; give `prepare` a bool, not the context. Whatever the terminals; nothing else changes: `Source` line, run log and `source.license` are as in 3.8.0.
7. `common/terminal.rs`: `Terminal::run` always pipes stdout. Add a run that says for each of the three streams whether it is this terminal; `run` calls it.

**No command that does not exist yet:** help, T1–T4 and the docs of this phase do not name `apvm license default`. The two errors of P2 do; they need a default file, which no command writes before P5.

**Edge cases:** `[OUTPUT]` in the cache directory with a default is refused as with `--license` (T1 came before it). `| tee`, `> file`, `2>/dev/null`, `$(…)`, `</dev/null` and `--json` on a terminal: no license, T2. `--timeout` starts after all of this. An approved retry uses the same license (`Job::license`).

**Tests:** `use_of`: every row and their order. Unit: no default → `licenses.json` broken or missing stops nothing and nothing is told; other plugins and `--warm-cache` touch no file. `cli_license_build.rs`, all three streams on the terminal: default → licensed zip, name, T1 before `Building`, `License:`, the warning, the key nowhere (`holding_the_key`); `--license agency` wins; `--no-license` → output identical to a run without a default; default gone, default file broken, its folder without access, `licenses.json` 0644, stored key as `--ver` → refused before anything is built, T1 or T1b before the error. **Each of the three streams alone not a terminal** (stdout a pipe is `| tee` and `$(…)`, a file is `> file`), none a terminal, and `--json` on three terminals → plain zip, T2 (`--json`: `license: null`, one notice), also with a broken `licenses.json`. No default: `text_names_the_license_and_is_the_same_without_one` unchanged. `usage.rs`: next to `--no-license=SECRETx`, `–no-license SECRETx`, `—no-license SECRETx`, `--no-licence=SECRETx`, `--no-license-SECRETx` and `list --no-license SECRETx`, nothing typed is quoted; `list --no-license` names the option, `build a b --no-licence` has the tip `--no-license`; `–no-license` as output, reference and `-s` value is refused. `wp install`: T4 with and without `--dry-run`, not with either option, not for `backwpup`, not for `--zip`; no key on the (fake) site. Samples (always `--json`): `build--default-license-not-used`, `wp-install--default-license-not-used` (dry run).

**Docs:** the option and T2, T4 where options and notices are listed: `cli/README.md`, `SKILL.md` (build table, `wp install` row), `references/json.md` (kinds; "next to `--license` or `--no-license`"), `references/sites.md` (syntax, T4 in the warnings), AGENTS.md (`--no-license` for `build` and `wp install`; the new notes).

**Done:** the table of §2 holds in tests with the real binary; without a default nothing differs from 3.8.0 but D22.

### P5. `apvm license default`

**Goal:** the default can be set, seen and cleared, every `license` command tells it, and the docs explain it. **Files:** as P3 without its `KeyTyped` files, plus `cli/src/main.rs` (long help of `license`), `cli/src/commands/build.rs` (help), `cli/src/paths.rs` (layout comment).

- `DefaultArgs { name: Option<String>, unset: bool }`, `--unset` conflicts with the name. Help: `Show, set or clear the license apvm build uses without --license`; long help: paragraph E.
- The help of `build`'s `--no-license` and `--license` gets `(see `apvm license default`)`.
- Texts and documents of §3 "Results". `list` and `show`: an error of `default_license()` is T3 (`console.notice`). `default` alone reports that error as its own (exit 1).
- `add`, `edit`, `remove` read `default_license()` before their change (`remove`: before the question; the store does the clearing). `DefaultNotStored`: T3b once something is written, T3 if `edit` changes nothing, `false` in the document. Any other error → T3 in `edit` and `remove`, and `default`/`was_default` is `null`, never `false`: apvm does not know. `add` says nothing about a broken file: it did not concern the default.
- `edit`: the second line of the text when renamed.

**Tests:** every row of "Results", text and JSON; `list` without a default is byte for byte the 3.8.0 text; set to an unknown name / to a key (unrepeated); set over a broken file; `--unset` twice, and with a broken `licenses.json`; rename and remove of the default; `add --replace` keeps it; `list`, `show`, `edit`, `remove` with a broken default file: T3, `null`, the change is made, the file stays; `add`, `edit`, `remove` with a leftover name: T3b; a license called `default`: set, shown, removed; `APVM_LICENSES` moves the default too; on the terminal, `license default reseller`, then a build uses it. Samples: `license-default` (set), `--shown`, `--none`, `--unset`, `--unknown`; `license-list` (with a default), `license-list--default-unusable`, and the additive fields in `license-list--empty`, `license-remove`, `license-edit*`, `license-show` (these existing samples change by one field each: say so in the commit).

**Docs:** `cli/README.md` (License Command; "License in the zip": when the default counts, `--no-license` in scripts; path table; uninstall sentence: kept, as the licenses), root README's license bullet, `SKILL.md` (table and text of `apvm license`, `--license` section, path table, error table), `references/json.md` (license), AGENTS.md (sub-command `default`, `license`'s `--unset`, the throwaway rule: `APVM_LICENSES` covers it), WL (see "Changes to WL"). The skill tells agents: **you may have a terminal, so for `wp-rocket` always pass `--no-license`, unless the user wants the key in the zip, then `--license <NAME>`; never set a default unasked.** Its examples of `apvm build wp-rocket` follow that.

**Done:** suite green; README, skill, help and paragraph E say the same about when the default counts.

### P6. Node.js: proof and docs

**Goal:** pin that a default never licenses a Node.js build. **Files:** `napi/src/license.rs` (test, module comment), `__tests__/license.test.ts`, `napi/README.md` (Licenses). No API, so no `.d.ts` change.

**Tests:** a default file beside the licenses (written by the test, format of D6): `build()` without `license`, and with `null`, gives a plain zip and `license: null`, also in a process whose three streams are a terminal if the suite can make one, else say so; `license: 'reseller'` works with a default set, and with a broken default file.

**Docs:** one bullet: a default license of the CLI is never used here, pass `license`; managing licenses stays the CLI's. Without the command's name, as this phase may be merged before P5.

### P7. Release 3.9.0

The one release of this plan and replace-chrono; authorized by the user with the request (2026-12-27). Depends on every phase of both, each audited and merged. One person or worker, nothing in parallel.

1. **Final audit** of `v3.8.0..develop` by someone who wrote none of it: code between the phases, compatibility, notes.
2. **Version bump** (`chore: release 3.9.0`): `Cargo.toml` (workspace), `Cargo.lock` (`cargo update -w`: only workspace crates change), `package.json` and `package-lock.json` (root fields), both version mentions in `SKILL.md` (a test requires it). Not the generated napi files.
3. **Skill gate** on the binary of exactly this commit: walk `--help` of every command recursively (3.8.0 had 60; expected 63: `license default`, `edit`, `show`), compare commands and options with `SKILL.md`, `references/*.md` and AGENTS.md **in both directions** (every option is documented for its command; every `--option` and `apvm …` line in them exists), then run what changed since `v3.8.0` and compare texts, codes and `--json` with the skill. A later change of code repeats it.
4. **3.8.0 and 3.9.0 on the same files** (throwaway `HOME`, released 3.8.0 binary): with a default set by 3.9.0, 3.8.0 lists, adds, removes and builds; after 3.8.0 removed the default license, 3.9.0 behaves as D9 and D8 say. And the counterpart for the cache, as replace-chrono asks.
5. **Release notes** (plain language, as 3.8.0's): edit, show, default; "Worth knowing": the default counts only for `apvm build` with stdin, stdout and stderr on a terminal and without `--json`; a script started by hand in a terminal may use it, so put `--no-license` into it; installs and Node.js need the name; the other differences of D22; `wp install` can have one more warning; a default set with 3.9.0 is unknown to 3.8.0. Rust: new methods and an error variant; the changed types of replace-chrono.
6. **Push, CI green on all three systems** (about 20 min; no push meanwhile). Then fast-forward to CI's commit `chore: update NAPI binaries` and **tag that one**: `git tag -a v3.9.0 -m "apvm v3.9.0"`; pushing the tag starts `release-cli.yml`.
7. **After it:** five assets against `checksums.txt`; notes set; `apvm update` from 3.8.0 to 3.9.0 in a throwaway `HOME`, with the global skill refreshed; this plan, replace-chrono and WL (§7, D1) marked released and trimmed to facts, decisions, rules, risks, not verified, later; worktrees and builds removed.

**Done:** the release is public, the update works, the plans say so.

## 8. Rules for later changes

- **The default supplies a name, nothing else.** It must never reach core's build or `apvm wp install` by another way than `--license`'s.
- **Who applies it must check for a terminal on all three streams,** and tell it before the build starts.
- **Never read `licenses.json` to find out that there is no default.**
- **A new option about licenses** follows the one rule of `usage::is_option_word`, and `quotes_no_value` if its own name may be quoted.

## 9. Not verified

- 3.8.0's behavior with the new file was run on Linux (arm64) only; the code has no system-dependent part there.
- The terminal rule on Windows, by reading only: consoles and Windows Terminal are terminals, and `is_terminal` is documented to recognize msys/cygwin pseudo-terminals, so Git Bash's mintty is expected to count too. There is no automated terminal test on Windows.
- Which agents and CI services give their jobs a pseudo-terminal: with a default set on such a machine it would apply (R1).
- Whether the user wants the default for installs too (D1).

## 10. Later, if wanted

- **The default for `apvm wp install`,** as a confirmation of its own: a new `Reason` in `confirm.rs` (`puts the default license 'reseller' on them; a site's own license may be replaced`), so that it always asks, `-y` answers, and it is never used without a terminal. T4 then stays only there.
- A license per site or group in the inventory: a better answer than a default for many sites.
- Managing licenses from Node.js.
