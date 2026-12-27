# `apvm license edit`, `show`, and a default license

Status: **released** in **3.9.0** (2026-12-27), with [replace-chrono](replace-chrono.md). The five assets match `checksums.txt`, and `apvm update` from 3.8.0 to 3.9.0 was tested, the refreshed skill included. Builds on [wp-rocket-license](wp-rocket-license.md) ("WL"; its decisions, §3 and §4 stay in force). This file keeps the facts and decisions, what is protected and what not, the rules for later changes, the limits and what was not verified. The behavior is documented once, for users: [commands](../../crates/cli/README.md#license-command), [when the default counts](../../crates/cli/README.md#license-in-the-zip), [`--json`](../../.claude/skills/apvm-cli/references/json.md#license), [Rust](../../crates/core/README.md#licenses). Paths are under `crates/`. Keys and emails here are fake.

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
| `build … develop –no-license` (a pasted long dash) is accepted: the word becomes `[OUTPUT]`. The same with `–license` is refused | run with 3.8.0; its `usage::is_license_option` |
| What starts with dashes and `license` is matched **by prefix, for every command**: `list --licensefoo` gives `unexpected argument found` without the quote; `list --license` keeps it, thanks to `quotes_no_value` | run with 3.8.0; its `is_option_word` in `cli/src/usage.rs` |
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

## 2. When the default counts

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
| T1b | – (never with `--json`) | `Note: No --license given: a default license, if one is set, can't be used; --no-license builds without one.` (before the error; also when apvm cannot tell whether there is a default) |
| T2a | `default_license_not_used` | `Note: The default license is not used with --json: pass --license <NAME> to put one into the zip, or --no-license.` |
| T2b | as T2a, but never with `--json` | `Note: The default license is used only when stdin, stdout and stderr are all terminals: pass --license <NAME> to put one into the zip, or --no-license.` |
| T3 | `default_license_unusable` | `warn  the default license cannot be used: <error>` (`license list`, `show`, `add`, `edit`, `remove`) |
| T3b | `default_license_unusable` | `warn  the default license was not stored any more, so there is none now` (`license add`, `edit`, `remove`, once they dropped it: D9) |
| T4 | `default_license_not_used` (in the report's `warnings`) | `warn  the default license is not used for installs: pass --license <NAME> to put one on the sites, or --no-license` |

## 3. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | **The default applies in `apvm build` only, never in `apvm wp install`.** The install says so (T4) | An install can silently replace, or switch off, the license a site has (§1), on a whole group, asks nothing when WP Rocket is new there, and cannot be undone by deleting a file. A name typed once per install is a small price. Can be added later without breaking anything; the reverse not |
| D2 | **Only when stdin, stdout and stderr are all terminals, and never with `--json`.** A check of its own; `prompt::on_terminal()` stays as it is for its other callers | The default saves *typing*. `out=$(apvm build …)` and `\| tee` show that a program takes the output, `--json` is for programs; such callers write `--license` once. Fails safe: the zip has no key, its usual name, and T2 says why. Not covered: what inherits all three terminals (R1) |
| D3 | **All sources:** forks, `--repo`, `--uncommitted`, `--from-repo`, `--no-cache`, as with `--license` | WL D11 holds: the build never gets the key, and approved code could read `licenses.json` anyway. T1 and the header `License: reseller` come **before** the question about untrusted code, so its answer is given knowingly |
| D4 | **`--warm-cache`: the default is ignored, silently.** `--license` stays refused there | Nothing is delivered; warming must not start to fail because a default is set |
| D5 | **Opting out: `--no-license`,** conflicts with `--license`, accepted by every plugin and with `--warm-cache`; in `wp install` it needs `<PLUGIN>`, as every build option | It is always true, so a release script can always pass it. No environment variable |
| D6 | **Stored in `<license file>.default`** (`~/.apvm/licenses.json.default`): `{"version": 1, "name": "reseller"}`, pretty-printed as `licenses.json`. Same rules as the license file (`0600`, owner, no link, 1 MiB, atomic, unknown fields refused, a newer version recognized first), same lock (`licenses.json.lock`) | §1. The path follows `APVM_LICENSES`, so tests and containers isolate it without a new variable |
| D7 | **A default is set only to a stored license** and is a name, not a copy: `edit` and `add --replace` of that license change what the default gives. **Rename: the default follows. Remove: the default is cleared, and told.** `add` never makes a license the default, also not when a name left over in the file fits. **Exception:** a default file that cannot be used is left alone by `add`, `edit` and `remove`, and told (T3): once repaired, the name in it counts again if a license has it | Nothing may become the default without `license default` |
| D8 | **Where the default counts, a problem refuses the build** (exit 1, before any work): default file broken, not private or not readable (its folder included), license gone, `licenses.json` unusable, a typed value that holds a stored key. **Where it does not count** (T2, T4) only whether something is at the default's path is looked at, so nothing about licenses can stop a program | At the terminal the user expects a licensed zip and learns it before minutes of building; T1/T1b names the way out. Never silently without a license. For plugins without a license nothing is looked at |
| D9 | **A default that names no stored license** is never repeated in a message (WL D16); the next change of the licenses drops it, and says so (T3b). In a file that cannot be used the name is unknown: that file stays, and T3 says so | It can only come from 3.8.0's `license remove`, a crash or a hand edit |
| D10 | **WL D16 with the default:** the same check (`LicenseStore::get_unless_typed`) over the same `typed()` lists. Where the default does not count, and with `--no-license`, `licenses.json` is not read, so a key typed as another value shows as in 3.8.0 | One path: the default only supplies the *name*, all after that is the code of `--license` |
| D11 | **`--no-license` is protected like `--license`, by the same rule:** any argument that starts with dashes and `license`, `licence`, `no-license` or `no-licence` (prefix, any case, any dash, every command). clap's refusals next to it quote nothing typed (`'…'` for `--no-license=SECRETx`); `list --no-license` keeps its quote (`quotes_no_value`), a misspelling such as `--no-licence` or `--no-license-foo` loses it, as `--licensefoo` today. As a value of `build` or `wp install` it is refused (exit 2), also after white space or an invisible character pasted with it (`./out<NBSP>--no-license`): the first word of a value counts by prefix, a later one only in full or with `=`, and not with a single plain hyphen, as a folder can be called `my -license files` | One rule instead of two. The last part is a security rule: a pasted `–no-license` would become `[OUTPUT]` and the default would apply |
| D12 | **`edit`: key only by `--new-key` (prompt) or `--key-stdin`** (one line from a pipe; on a terminal it asks, as in `add`). Not `--key`: next to `server edit --key <PATH>` it invites a value | WL D5 |
| D13 | **`edit` checks all it can before it asks for the key:** new name and email (shape), the license, whether the file may be changed, a taken new name. Then writes only if the license is still exactly the one it started from, under the lock; else `inventory_changed` | WL §4 (no lock during a question); same rule as `remove` |
| D14 | **No option given: exit 2** (clap group, as `server edit`). **Same values: exit 0**, `License 'reseller' is unchanged.`, nothing written | Pattern of `server edit` |
| D15 | **Renaming onto another license is refused,** `--replace` does not exist here: `a license named 'agency' exists already: choose another name, or remove that one first` | Two licenses would become one by a typo |
| D16 | **`add --replace` stays** as it is: it sets everything at once | Compatibility |
| D17 | **`edit --name` is refused when it holds any stored key** (`KeyTyped`, unrepeated), the email is not searched | Names are shown everywhere. An email with a key in it cannot come from a slip: a key has no `@` (`License::new`) |
| D18 | **`show` prints name, email, `key  stored, never shown`, default yes/no, file.** Over `list` it adds: one license by name with an exit status for scripts, and the default. 3.8.0 had left it out on purpose | The user asked for it. No length, no first characters, no hash of the key |
| D19 | **`list` text is byte for byte as in 3.8.0 without a default;** with one, a line `Default: reseller` before `File:`. A default that cannot be used is a warning (T3), never an error, in `list`, `show`, `add`, `edit` and `remove`; what they cannot tell is `null`, not `false` | They are the commands one looks and repairs with |
| D20 | **Node.js and the Rust library: no default, no API for edit/show/default in Node.js.** The Rust `LicenseStore` gets the methods; its docs say that a front end must decide and tell | WL D14: nothing becomes licensed silently for a caller. Managing licenses stays the CLI's |
| D21 | **A default stays unknown to `apvm config`.** A license may itself be called `default` (`apvm license default default`): the name is an argument, never a sub-command | It is no setting of `config.json` |
| D22 | **What differs from 3.8.0 without a default:** `--json` of `license list` and `remove` has one more field; a value of `build`/`wp install` that starts like `–no-license`, or has `--license` or `--no-license` as a later word, is refused, and errors next to such a word quote nothing (D11); the text of `KeyTyped` names `edit` too; `license add` and `remove` without a name say which argument is missing (`<NAME>`, also in the `problems` of `--json`); on a terminal, `apvm build wp-rocket` is refused when apvm cannot tell whether there is a default (D8): the folder of the license file may not be searched, or `APVM_LICENSES` can name no file: `/`, `.`, a path that ends in `/` or `..`, one below a file, or a name too long once `.default` is added. `--no-license` builds | All needed by the above, none touches a normal build |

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
| A Node.js caller | D20, pinned by tests (`__tests__/license.test.ts`) |
| A key typed as default, new name or next to a build with a default | `NotFound` unrepeated; D17; D10 |
| Someone else writes the default file | Needs your rights (`0600`, owner checked); could only choose among your own licenses |

`licenses.json.default` holds no secret, but a name; it gets the strict rules because it decides where a key goes.

## 5. Rules for later changes

- **The default supplies a name, nothing else.** It must never reach core's build or `apvm wp install` by another way than `--license`'s (`BuildArgs::license_called`, which looks for typed keys).
- **Who applies it must check for a terminal on all three streams,** and tell it before the build starts. The CLI's check: `View::all_terminals`, made once per run; `--json` is decided before it.
- **Never read `licenses.json` to find out that there is no default.** `has_default()` reads no file and is `false` when it cannot tell: for the "not used" notes (T2, T4) only. Where the default counts, `default_license()`: `None` only when nothing is at the default's path.
- **Notes about a default that is not used are best effort** (`View::try_tell`): a stderr that cannot be written must not stop a program (D8). T1 and T1b are not: without them, no licensed zip.
- **A new option about licenses** follows the one rule of `license_option` in `cli/src/usage.rs` (D11), and `quotes_no_value` if its own name may be quoted.
- **A new `license` command** that changes something calls `Known::read_to_change` right before the change and after any question, then `tell_after_change()`; one that only looks calls `Known::read` and `tell()` (`cli/src/commands/license/default.rs`). One that fails or is declined tells neither. T3b is left out when a default exists after the change: another apvm was in the middle of renaming it.
- **The store keeps the default right by itself** (D7, D9; `core/src/license/store/default.rs`) but does not report it: front ends read it before the change. A default file that cannot be used stops no change; any other I/O error while reading it fails the change before anything is written. `set_default` replaces broken, too large or newer content; it and `clear_default` refuse a link, a folder, a file others can read or own.
- **`default_license()` takes no lock:** during another apvm's rename or removal of the default it can give `DefaultNotStored` once.
- **`update_unchanged` neither compares nor searches:** `new` equal to `old` is written and gives `true`; "unchanged" (D14) and other licenses' keys in the new name (D17, `get_unless_typed`) are the caller's to check.

## 6. Remaining risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | What inherits the whole terminal (a script started by hand, `make`, `npm run`, an agent or CI job with a pseudo-terminal) delivers a licensed zip under another name | Only once a default is set on that machine; T1 and the warning are then on that terminal; the text of `license default`, README and skill say: put `--no-license` into scripts. Capturing, piping or `--json` switches the default off (D2). A script that expects the usual name breaks rather than uploading the key; one with `*.zip` does not |
| R2 | Someone gets used to the default and shares a zip | Table above; `apvm license default --unset` |
| R3 | "I set a default and it is not used" (`\| tee`, `> file`, `--json`, installs) | T2 and T4 say it each time, with the option to pass |
| R4 | Two files drift apart | One lock for both; the order of writes (`LicenseStore::save_both`); a default that names nothing is refused loudly (D8), never guessed |
| R6 | 3.8.0 removes the default license, and later someone adds one of the same name with 3.8.0: the old choice is alive again | T1 shows it. 3.9.0's own `add` drops it (D7, T3b) |

## 7. Not verified

- 3.8.0's behavior with the new file was run on Linux (arm64) only; the code has no system-dependent part there.
- The terminal rule on Windows, by reading only: consoles and Windows Terminal are terminals, and `is_terminal` is documented to recognize msys/cygwin pseudo-terminals, so Git Bash's mintty is expected to count too. There is no automated terminal test on Windows; the end-to-end tests of licenses (`cli/tests/cli_license*.rs`, real builds in `__tests__/license.test.ts`) run on Linux and macOS only.
- Which agents and CI services give their jobs a pseudo-terminal: with a default set on such a machine it would apply (R1).
- Whether the user wants the default for installs too (D1).

## 8. Later, if wanted

- **The default for `apvm wp install`,** as a confirmation of its own: a new `Reason` in `confirm.rs` (`puts the default license 'reseller' on them; a site's own license may be replaced`), so that it always asks, `-y` answers, and it is never used without a terminal. T4 then stays only there.
- A license per site or group in the inventory: a better answer than a default for many sites.
- Managing licenses from Node.js.

**Found during 3.9.0 and left alone,** neither is about licenses:

- A text `apvm wp install` that builds aborts when its build tells something on stderr (a warning, `Build failed: …`, with `--verbose` every line) and stderr cannot be written: `status::print_line` panics. So since 3.8.0 or before; with `--json` such a write is ignored.
- Node.js accepts `outputDir: ''` and writes into the current directory. The test `rejects with error for empty outputDir` (`__tests__/apvm.test.ts`) passes only because its pull request does not exist.

## 9. Phases

Done: P1 (store: change a license), P2 (store: the default), P3 (`license edit`, `show`), P4 (`apvm build` uses the default, `--no-license`, the note of `wp install`), P5 (`license default`, and the default in the other `license` commands), P6 (Node.js: proof and docs), P7 (release 3.9.0, for this plan and replace-chrono; notes in the [GitHub release](https://github.com/wp-media/automation-plugin-version-manager/releases/tag/v3.9.0)).
