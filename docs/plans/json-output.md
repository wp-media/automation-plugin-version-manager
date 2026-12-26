# `--json` for every command

Status: **implemented** (2026-12-26), for **3.6.0** with [build-cancel-and-hardening](build-cancel-and-hardening.md) ("BC"), whose P3 releases both. This file keeps the decisions, the limits, what is open and what was not verified. The contract is documented once, for users: [json.md](../../.claude/skills/apvm-cli/references/json.md) (rules, documents, `notices`, codes, exit statuses) and [sites.md](../../.claude/skills/apvm-cli/references/sites.md) (the `wp` documents and the inventory's reads).

## TL;DR

- `--json` is a global flag. With it, stdout holds exactly one document in the schema-1 format, on success and on failure; progress, questions, warnings and `Error:` stay on stderr.
- Warnings and advice without a field of their own are in `notices`. What has no JSON form is one rule (D16).
- Text output did not change by a byte, except that no home directory and an unusable token are errors instead of a panic (exit 101).
- **Guarantee:** a command without a JSON path does not compile, and one without a sample run by the real binary fails the tests (§3).

## 1. Decisions

| # | Topic | Decision | Why |
|---|---|---|---|
| D1 | Flag | `json: bool`, `global = true`, on `Cli`. `server`, `site`, `group` and `wp` also declare it on their own commands: the same clap id, so the value reaches the inner field from any position. | A global flag cannot satisfy the "at least one change" group of `server edit`. |
| D2 | `wp run` | `--json` before `--` is apvm's, after it WP-CLI's. | clap does it. |
| D3 | With `--quiet` | Refused after parsing, with clap's own error, a document and exit 2. | A global `--json` before the subcommand bypasses `conflicts_with`. |
| D4 | Codes | `Failure::Command { error, fallback }`: `core_code`, except that `build_failed` becomes the command's fallback (`cache_failed`, …) and a storage `InvalidInput` becomes `invalid_input`. `cache_damaged` and the `skill_failed` of a target are internal: those runs print their own report. | `deploy::error_code` returns `build_failed` for any unknown core error, and is shared with napi: changing it would change its codes. |
| D5 | Argument errors | `--json` is looked for in the raw arguments before the first `--`; clap's message is the document, its tips and usage are hints, its text goes to stderr as ever. | clap fails before giving the flag. |
| D6 | Questions | Asked on stderr, only when stdin **and** stderr are terminals. Declined: `aborted`, exit 0. Otherwise, without `-y`: `confirmation_required`, exit 1. Also for `cache clear` and `uninstall`, which in text read a piped answer. | One rule for all JSON users; a question nobody sees must not wait, nor take a typed `y`. |
| D7 | Trust question of a build | The same condition, in text too; else `not_approved`. | Existing rule. |
| D8 | Build progress | One final document; no event stream. | NDJSON would be a second contract; it can come later behind its own flag. |
| D9 | `update`, `uninstall` | The document is printed last: the running process survives the replacement or deletion of its file. The new binary is called without `--json` (frozen contract). | |
| D10 | Update notice | stderr, terminal only: the one deliberate output without a JSON form. No `update --check`. | It cannot corrupt stdout. |
| D11 | Closed pipe | With `--json` writes are best effort: the exit status is the command's outcome, never 141. Text keeps 141. | A script must learn the outcome. |
| D12 | Secrets | A stored token is always masked, with no way to print it. No document repeats what was typed to `config` in an error, nor a value of an unreadable config file (`Failure::Redacted`); stderr keeps the text. | stdout is what gets logged. |
| D13 | Paths not in UTF-8 | `path.display().to_string()`, never a `Path` for serde. | Serializing one is an error, after the work is done. |
| D14 | Text mode | JSON has its own entry point; the text functions keep their signature and output. | |
| D15 | Who prints | One `match` without `_` in `main` (`reply`), and one in each group. `Reply::Document`: `main` prints it. `Reply::Printed`: `server`, `site`, `group` and `wp` printed their own. Rules for a new one: `commands/json.rs`. | Exactly one document; a new command does not compile without a path. |
| D16 | What has no field | Only colors, blank lines, headings; progress (spinner, `Downloading…`, `--verbose`); a question and the plan shown before it; sentences that repeat a field; D10. The rest is a field or a notice. Logs asked for with `RUST_LOG` go to stderr and are not counted as output of a command (to be confirmed by the user, §4). | One rule to review against. |
| D17 | Partial results | A command that fails after telling or changing something prints its document with `ok: false` and the cause, or an error document with notices (`build`, `site unlock`; `wp install` adds the finished `build`). | It was reproducible only from stderr. |
| D18 | Raw text | Names, versions, paths and `wp run` output are raw. Sentences and excerpts of a site's output come as the libraries give them: escaped, possibly cut. | JSON escapes already. |
| D19 | Existing documents | Schema 1 only gains fields. So `warnings` holds strings in `site test`, `wp list`, `wp status` and `{kind, message}` in the other `wp` documents; new documents use `notices`. `message` may have several lines. | |

## 2. Limits of the contract

The user-facing ones are in json.md ("Limits"). Also:

- `server list` lacks the effective destination and `server defaults` the built-in values its text shows; `server show` has both. Adding them (`destination` on each item, `built_in`) changes documents that existing tests pin whole.
- `add` with a failed test: the same document whether the answer was no or nobody could be asked; the reason is on stderr. On purpose, so both unanswerable cases read alike.
- A sample proves a document's shape, not that a new *line of text* reached it: the rule in `CLAUDE.md` covers that in review.
- A full disk can cut the document with exit 0 (every write is best effort).

## 3. How it is guaranteed

`crates/cli/tests/cli_json/` (how to add a document: its module docs) runs the real binary:

- It walks the commands from `apvm --help --json`: each one that can run needs a row, and a row a run that exits 0. Only `update`, which asks GitHub, names a unit test instead.
- Each sample runs twice (`--json` after and before the command, the second time with stderr closed) and must print exactly its file in `samples/`, laid out as `json_document` does, with no ESC character, token or real path.
- Every command answers `--help --json` and a bad flag with one document.
- `CI` set: a sample that cannot run fails instead of being skipped. As root, or as an id without a name, some samples fail.

## 4. Open, for later

| Point (the first three: for the user to decide) | Proposal |
|---|---|
| `build --warm-cache` ends with `Artifacts (now cached)` and `(now cached)` also when caching is off or failed. JSON is right (`path: null`, a `build` notice). | Say it only when the files are there, as `is_kept` in `commands/build/json.rs` decides; needs a change of text. |
| An unusable output directory gives `IO error: Permission denied (os error 13)` without the path. The text's header names the directory, the document does not. | Add the path where core creates and writes the output directory; needs a change of text. |
| `RUST_LOG` logs have no JSON form, and the rule in `CLAUDE.md` does not name them. | Name them there as an exception. |
| `server list` and `server defaults` (§2). | Add the two fields, with the tests that pin the documents. |

## 5. Not verified

- `update --json` end to end on macOS. Checked by hand on Linux arm64: already latest, updated (a copy built as 0.0.1), binary not replaceable.
- Windows: `uninstall --json` and `update --json` were read, not run (self-replace 1.5.1). An error after the exe has left `bin/` (its helper process does not start) is reported as "not removed", in text too.

## 6. Phases

All done: J0.1–J0.4 (stderr in one function, no home directory, shared fake server, unusable token), J1.1A–J1.5 (notices, global flag, argument errors, documentation, coverage test), J2.1–J2.3 (`config`, `cache`, `info`), J3 (`build`), J4.1–J4.7 (`server`, `site`, `group`, questions nobody can see, damaged locks), J5.1–J5.3 (`skill`, `update`, `uninstall`), J6 (`wp install`), J7 (gate closed, every line of text compared with D16).

**Notes for the release (BC P3):** `--json` everywhere; argument errors of commands that already had `--json` print a document too (stdout was empty); new codes; `notices`; new fields in `server defaults`, `wp install` and every wp change's result (`before`); `wp run` warning `output_cut`; `cache clear --json` and `uninstall --json` need `-y` without a terminal; with `--json` a question needs stderr to be a terminal too; the token stays masked; no home directory is an error, exit 1 (status queries 2, one-site `wp run` 255); a token that cannot be sent is an error; `site unlock` frees a damaged lock.
