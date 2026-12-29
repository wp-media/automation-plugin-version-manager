# apvm `--json` — documents, codes and exit statuses

With `--json`, every apvm command prints **one JSON document on stdout**, on
success and on failure. This file holds the rules and the documents of every
command that does not reach sites; [sites.md](sites.md) holds those of `wp` and
of the inventory's reads.

| Looking for | Go to |
|---|---|
| Rules, checking success | [Rules](#rules), [Examples](#examples) |
| `error`, `aborted`, codes, exit statuses | [Failures and refusals](#failures-and-refusals) |
| Warnings and advice | [`notices`](#notices) |
| `build` | [build](#build) |
| `list`, `info` | [list and info](#list-and-info) |
| `cache …` | [cache](#cache) |
| `config …` | [config](#config) |
| `container …` | [container](#container) |
| `license …` | [license](#license) |
| `server …`, `site …`, `group …` | [server, site and group](#server-site-and-group) |
| `wp …` | [wp](#wp) |
| `skill …`, `update`, `uninstall` | [skill, update and uninstall](#skill-update-and-uninstall) |
| `--help`, `--version` | [Help and version](#help-and-version) |

## Rules

- `--json` is global: it works before or after the subcommand. For `apvm wp
  run` it goes before `--`; after it, it is WP-CLI's.
- Every document starts with `"schema": 1`. Schema 1 only gains fields: ignore
  the ones you do not know.
- stderr keeps the progress, questions, warnings and `Error: …` lines. Do not
  parse it: the document has everything but progress, the questions with the
  plan shown before them, and the "update available" notice. Logs asked for
  with `RUST_LOG` also go to stderr and are no part of the document.
- Exit statuses are those of the text output, except that a reader that closes
  stdout or stderr never changes them (no `141`).
- `null` means unknown or not applicable. The documents below always have
  every key unless said otherwise; inventory records omit unset fields, and the
  older `wp` documents some keys ([sites.md](sites.md)): treat a missing key as
  `null`.
- `ok` exists only where part of the work can fail; `false` goes with a
  non-zero exit status.
- Sizes are bytes unless the name says otherwise (`tmp_free_kib`), times RFC
  3339. Bytes that are not UTF-8 become `U+FFFD`.
- Escape text before showing it on a terminal: names, versions, paths and `wp
  run` output are raw. Not exact, as control characters may be escaped already
  and long values cut: sentences (`message`,
  `reference.description`, `holder`, a step's `text`) and excerpts of a site's
  output (`failure.stderr`, `php_notices`, ownership `entries`, the paths in
  `login`). A `message` may have several lines.
- Questions are asked on stderr, and only when stdin and stderr are both
  terminals: with `2>/dev/null` nobody would see them. Else pass `-y`, or
  `--trust-fork` for the code of a build; without it the command is refused
  (`confirmation_required`, `not_approved`), never reported as declined, and
  what it asks about is not done. In text mode a terminal on stdin is enough,
  except for the code of a build, and `cache clear` and `uninstall` read a piped
  answer.
- A license key is in no document and on no stderr, not even masked. What is
  typed to `license`, or next to `--license` or `--no-license`, is not repeated when it is refused:
  a bad value is `…` (`invalid value '…' for '--timeout <SECS>'`).
- A stored token is always masked, and the documents of a failed `config`
  command never repeat what was typed. In what a build's command printed,
  `[REDACTED]` replaces apvm's GitHub token and the values of the credential
  variables (`GITHUB_TOKEN`, `NPM_TOKEN`, …), each secret in `COMPOSER_AUTH`
  too, in the text output as well. Not hidden: values under 8 characters, and
  a `username` in `COMPOSER_AUTH` under 16.

Limits:

- A crash (a bug, exit 101) or a signal gives no document. An empty or cut
  stdout (such as a full disk) is not valid JSON, even with exit 0.
- `apvm help <cmd> --json` is an argument error: use `apvm <cmd> --help --json`.
- `wp is-installed` and `is-active` refuse `--json` with `--quiet`.
- A `wp` change that ends before its report (refused, declined, failed build)
  does not hold the plan: get it with `--dry-run --json`.
- A secret typed outside `config`, `license` and `--license` (`apvm <secret>`), or as the value of
  `config set cache-dir`, is shown like any other text.

## Examples

```sh
# Did it work? Keep the exit status; the document says what happened.
status=0; doc=$(apvm wp list -g qa --json) || status=$?
# The same from the document alone (fails on an empty one too):
jq -e '.error == null and .ok != false' <<<"$doc" >/dev/null
# A declined question also passes: test .aborted when that matters.

jq -r '.error | select(. != null) | "\(.code): \(.message)"' <<<"$doc"
jq -r '.notices[]? | "\(.kind): \(.message)"' <<<"$doc"
```

## Failures and refusals

```text
error    {error: {code, message, problems: [{location, message}]}}
aborted  {operation, aborted: true, ok: true}
```

- `error`: the command failed or was refused before it had a result to report.
  `location` names the flag or argument, or the place in a file, and is `""` for
  a problem of the whole (nothing selected, a file too large); `problems` may
  be empty. What to do is in `message` or a [`hint`](#notices) (for refused
  arguments the tips and the usage, except with `config`; with `license`, `--license` or `--no-license` no tip
  that quotes an argument, and with `license` one that says so); for connection tests
  in `error.remedies`.
- `aborted`: you declined a question; nothing changed, exit 0. `operation` is
  `cache clear`, `license remove`, `server remove`, `site remove`, `site unlock`, `group remove`
  or `uninstall`; for `wp` commands the bare name (`install`, `run`), with
  `dry_run: false` too, except `run`.
- Both also have [`build`](#wp) when a `wp install` ended after its build finished.
- A command that has results to report prints its own document with
  `"ok": false` instead, the causes in the fields named in its section.

| Exit | With `--json` |
|---|---|
| 0 | done; `aborted`; help, version |
| 1 | `error`, or `ok: false` |
| 2 | argument errors (`invalid_input`), a missing subcommand included; for `wp status`, `is-installed` and `is-active`, any refusal before connecting |
| 3 | `wp status`, `is-installed`, `is-active`: something could not be checked |
| 1–254, 255 | `wp run` on one site: WP-CLI's status; 255: apvm could not run it or see it end |

Per `wp` command: [all exit codes](sites.md#all-exit-codes).

| Code | When |
|---|---|
| `invalid_input` | arguments, unknown plugin or git reference, an unusable `--repo` or `--from-repo`, a private repository without a token, an unusable GitHub token, config file not readable or not valid, a refused license name, email, key or file, no home directory |
| `confirmation_required` | a question, no `-y`, and stdin or stderr is not a terminal (`message` says which) |
| `not_approved` | the code to build was not approved |
| `build_failed`, `build_timed_out` | the build failed (an unusable output directory included: `message` names it), or passed its time limit |
| `cache_failed`, `config_failed`, `license_failed`, `skill_failed`, `update_failed`, `uninstall_failed` | any other failure of that command |
| `container_unavailable` | `build` and `wp install` with `--container` (or `container` in config), `container clean`: no Docker or Podman, or it does not answer, refuses the user or is not one that builds use, or apvm runs in a container |
| `container_failed` | `build`, `wp install` in a container: its image or container failed, the connection to the engine was cut off, no space, no usable zip, its PHP is too new for this apvm, Podman's settings give every container something of this machine and the code is untrusted, or the plugin (this version of it) has no container build. A build command that fails is `build_failed` |
| `internal_error` | should not happen |

Codes of the inventory, SSH and sites: [all error codes](sites.md#all-error-codes).

## `notices`

Any document may end with `notices: [{kind, message}]`: warnings and advice it
has no other field for. They come with success too and do not mean a problem.
The key is absent when there are none.

| Kind | From | Says |
|---|---|---|
| `hint` | any | what to do next: a remedy, `advice: …`, `diagnose: …`, `unlock: …` ([when to follow it](sites.md#site-unlock)), `recover: …`, `Or use --no-container: …` (only for trusted code), `To choose no engine: apvm config unset container-engine`, the [OPcache](sites.md#opcache) `Note: …` once plugin files changed |
| `version_ignored` | `build`, `wp install` | `--ver` has no effect for this plugin |
| `variants_ignored`, `output_ignored` | `build` | `--variants` or the output directory has no effect |
| `build` | `build`, `wp install` | a warning of the build or of its cache, e.g. that it did not wait longer for an identical build; in a container also that the engine cannot limit the build's memory or processes (`podman cannot limit memory and processes of a build …`) |
| `php_differs` | `build`, `wp install` | the build ran with another PHP than the lowest one the plugin supports, and what that may do to the zip; or its `composer.json` has Composer pick libraries for a newer one. Not when nothing was built, nor for a newer PHP when `composer.json` names the lowest one |
| `container_advice` | `build`, `wp install` | a build on this system would better run in a container (`--container`), and whether an engine is ready, silent or missing: for untrusted code (also when the question said it, or the build was refused), after `php_differs`, for WP Rocket and Imagify on Windows. One per build |
| `container_image` | `build`, `wp install` | the image for builds in a container is made now (once, until an apvm version changes it): what is downloaded, needed and kept, by which engine |
| `container_not_nested` | `build`, `wp install` | `container` is `true` in config, but apvm runs in a container itself, so it built there |
| `config_unreadable` | `wp install` | the config file cannot be read or is not valid, so the build will be refused until it is repaired, with `--no-container` too. The plan goes on. Why is only on stderr, as it may quote a secret |
| `license_in_zip` | `build` | the delivered zip holds the key of the license named (`--license`): do not share it |
| `default_license_not_used` | `build`, `wp install` | a default license is set, but not used: never with `--json`, nor for installs. The zip has no license; `--license <NAME>` puts one into it, `--no-license` silences this |
| `default_license_unusable` | `license add`, `edit`, `list`, `show`, `remove` | the default license can't be used, and why; or this change dropped one that was not stored any more |
| `reference` | `build`, `wp install` | the text's `Reference:` line without its label (`PR #12 (branch: x) @ a1b2c3d`), when the reference was resolved but no build finished |
| `unknown_token_prefix` | `config set` | the token does not look like a GitHub token (it is saved) |
| `config_exposed` | `config set`, `unset` | other users may read the file that holds the token |
| `relative_path` | `server add`, `edit`, `defaults` | a path that depends on the current directory was saved |
| `mirror_root_deprecated` | `site add`, `edit`, `show`, `wp ownership` | `mirror-root` acts as `mirror` |
| `saved_untested` | `server add`, `site add` | saved although its test failed |
| `host_key_trusted` | `server add`, `site add` | ssh trusted a new host key, and recorded it unless it says otherwise; only in an `error` document, as others have it in `test` |
| `inventory_read_only` | `server`, `site`, `group`, `wp` | the inventory is from a newer apvm |
| `lock_holder` | `site unlock` | who held the lock shown, when `holder` does not say it |
| `run_log` | `wp` commands with a dry run | path of the log of a run that failed before its report |
| `run_log_unavailable`, `run_log_incomplete` | `wp` | the log could not be started, or written whole |
| `targets` | `wp` | about the selected sites (a group without sites, one install twice) |
| `package_symlinks`, `package_several_plugin_files`, `package_ambiguous_variant` | `wp install` | about a `--zip`; the message starts with its file |
| `outside_git` | `skill install` | the project directory is not in a git repository |

`wp` reports hold their warnings in their own `warnings`, never twice.
Its `version_ignored`, `default_license_not_used`, `config_unreadable`, `targets` and `package_*` are
therefore notices only when there is no report (`error`, `aborted`).

## build

`apvm build …` and `--warm-cache`:

```text
{operation: "build"|"warm_cache", plugin,
 reference: {input, kind: "pull_request"|"branch"|"tag"|"commit"|"release",
             value: str, description,
             fork: {head_repo: str|null, head_label: str|null, trusted_owner: bool}|null},
 commit: str|null, commit_short: str|null, branch, version,
 version_override: {file, from, to, sites: [str]}|null,
 variants: [id],
 artifacts: [{variant: id|null, filename, path: str|null, size,
              origin: "built"|"cache"|"downloaded"}],
 local: {repo_dir, uncommitted: bool}|null, from_repo: "owner/repo"|null,
 license: name|null,
 container: {php: "7.4"|null, engine: "docker"|"podman"|null}|null,
 output_dir: str|null}
```

- `input` is the reference as typed, trimmed and without the `#` of `#123`.
  `description` is that of the text output, without the commit
  (`PR #12 (branch: x)`, `tag 'v1.0'`).
- `value` is always text: `"123"` for a pull request, else the name, tag or SHA.
- `branch` is a label: `tag/<tag>`, `commit/<sha7>` or `release/<tag>` when no
  branch was built, `owner:branch` for a fork.
- `commit` and `commit_short` are `null` for a release.
- `version_override` is `null` when nothing was rewritten: no `--ver`, the same
  version, or artifacts from the cache.
- `variants` are those delivered; `[]`, and `variant: null`, for a plugin
  without variants.
- With `--warm-cache`, `output_dir` is `null` and each `path` is in the cache,
  or `null` when the file could not be cached (exit 0; a `build` notice says why).
- `local` is set with `--repo`, `from_repo` with `--from-repo`.
- `license` is the name of the license in the zip (`--license`), else `null`; the
  file is then `wp-rocket-<version>-licensed-<name>.zip`. An unknown name, another
  plugin, or a value that contains a stored key is `invalid_input`; an output directory in the cache is `build_failed`.
- `container` is `null` for a build on the system and for a release. Its fields are `null`
  when all files came from the cache, which only knows that it was a container; else they are those
  of the files built now.

## list and info

```text
list  {plugins: [{name, owner, repo, private: bool}]}
info  {plugin: {name, repo_url, owner, repo, default_branch, private: bool, slugs: [str]},
       version: {requirement: "required"|"embedded"|"optional", default: str|null},
       variants: [{id, name, description, default: bool, slug: str|null,
                   marker: {path, needle}|null}],
       family: {conflicts_when_active: bool, shared_data: bool}|null,
       tools: [{name, required: bool, install_commands: [str]}]}
```

- With `requirement: "required"`, a `version.default` that is not `null` is used
  when `--ver` is missing.
- `variants[].default`: the variant is built when `--variants` is missing.

## cache

`report` (`issues` for `verify`) is `null` when there is no cache yet.

```text
info    {cache_dir, report: {total_bytes, builds_bytes, releases_bytes, build_count, release_count,
                             file_count, database_bytes, oldest_build: time|null, newest_build: time|null,
                             projects: [{project, builds_bytes, releases_bytes,
                                         build_count, release_count}]}|null}
clean, clear
        {cache_dir, report: {dry_run: bool, builds_deleted, releases_deleted, bytes_freed,
                             failures: [str]}|null}
gc      {cache_dir, report: {stale_build_rows, stale_release_rows, orphan_dirs_removed,
                             orphan_bytes_removed, stale_temp_files_removed, damaged_artifacts,
                             damaged_bytes_removed, failures: [str]}|null}
verify  {ok, cache_dir, check: "size"|"checksum",
         issues: [{project, filename, path,
                   problem: {kind: "missing"|"size_mismatch"|"checksum_mismatch"|
                                   "unreadable"|"invalid_record",
                             expected, actual, details}}]|null,
         remedies: [str]}
repair  {cache_dir, report: {outcome: "healthy"|"rebuilt"|"recovered",
                             quarantined_database: path|null, builds_adopted, artifacts_adopted,
                             entries_skipped, orphan_release_dirs}|null}
```

- `failures` lists what could not be removed; the exit status is still 0. What
  to do about those of `clean` and `clear`, and about `orphan_release_dirs`, is
  a `hint`.
- `clean`, `clear`, `gc` and `repair` wait, without a limit, while another apvm
  is changing the cache (`clean --dry-run` does not).
- `verify` with issues: `ok: false`, exit 1. `expected` and `actual` are
  numbers for `size_mismatch`, SHA-256 text for `checksum_mismatch`, else
  `null`; `details` is text for the last two kinds, else `null`.

## config

```text
config        {config_file, exists: bool, settings: [Setting]}
config get    Setting's fields
config set    Setting's fields
config unset  Setting's fields (now the default) + {was_set: bool, config_file_removed: bool}
config path   {config_file, exists: bool}

Setting = {key, value: str|null, source: "file"|"default", masked: bool}
```

The keys are `token`, `cache-dir`, `cache`, `container` and `container-engine`.
`value` is text (`"true"` for `cache`), `null` for a token or an engine that is not set;
`masked` is `true` only when `value` is a masked token. As
in text, `APVM_CACHE_DIR` and `GITHUB_TOKEN` are not taken into account.

## container

```text
container, container status
  {container: {inside: bool, engine: "docker"|"podman"|null, context: str|null,
               address: str|null, remote: bool|null, other_engine: "docker"|"podman"|null,
               other_problem: {reason, message}|null, problem: {reason, message}|null,
               images: [Image], leftover_containers, leftover_volumes, bytes}}
container clean
  {container: {dry_run: bool, engine, context, address, remote, other_engine, other_problem,
               images_removed: [Image], containers_removed: [name], volumes_removed: [name],
               bytes_freed,
               kept: [{kind: "image"|"container"|"volume", name, reason, message}]}}
Image
  {tag, kind: "base"|"php"|"nameless"|"download", php: "7.4"|null, bytes,
   created: time|null, current: bool, shared: bool}
```

- `status` exits 0 without a usable engine too; only a config file that cannot be read, or whose
  `container-engine` is neither of the two, is an error (`invalid_input`; `clean` too). `problem` says why no engine can be used: `reason` is
  `insideContainer` (then `inside: true`), `noEngine`, `notRunning`, `noPermission`,
  `notDocker` (`docker` works with Podman or another engine) or `tooOld` (Podman before 4.0). More may
  come: `message` says what to do, with the command when a setting helps;
  `engine` is then the one the problem is about, if any, and `images` is `[]`. `clean`
  fails instead (`container_unavailable`).
- `other_engine` is installed too, and not looked at. `other_problem` says why it cannot be used
  (`notRunning`, `noPermission`, `notDocker`, `tooOld`); `null` if it was not asked: only Docker is, when
  Podman is used and no `container-engine` is set. `address` may be another machine's
  (`ssh://[REDACTED]@…`); `null` for a Podman on this one, or when it is not known for sure.
- `remote`: whether the engine is, or may be, on another machine, which then gets the sources and is where
  `clean` removes; `true` with `address: null` when it is not known where. A Podman machine of this
  computer is none (`ssh://…@127.0.0.1:…`). `null` without a usable engine.
- `tag` is the full name with its tag; with its digest for a `download` left by an
  interrupted making; the id of a `nameless` image. `current: false`: of another
  apvm version, or `nameless`. `php` is also `null` for a version this apvm does not know.
- `bytes` of an image is without the image it stands on, so they add up. `shared: true`: an image
  of the user's has all of it too (their own tag, or built on it), so removing it frees nothing;
  `bytes_freed` leaves it out.
- `kept[].reason`: `running`, `starting` (containers), `in_use`, `needed` (an image on it
  stays), `making`, `young` (under 10 minutes, may just be being made), `refused` (by the
  engine; the only one for a volume). Things that stay do not fail the command. The user's own are not listed.
- With `dry_run: true` nothing was removed, and the rest is what would be.

## license

```text
license add     {license: {name, email}, replaced: bool}
license edit    {license: {name, email}, changed: ["name"|"email"|"key"], default: bool|null}
license list    {file, licenses: [{name, email}], default: name|null}
license show    {file, license: {name, email}, default: bool|null}
license remove  {removed: {name, email}, was_default: bool|null}
license default                    {default: {name, email}|null}
license default <NAME> | --unset   {default: {name, email}|null, changed: bool}
```

`replaced`: it took the place of one of the same name. `edit` has the license as it is
now; `changed` is in this order, `[]` when nothing was new and nothing was written.
`licenses` is sorted by name; when it is empty, `file` need not exist. No field tells the key.
`default` of `edit` and `show`, and `was_default`: whether it is, or was, the default
license; `null` when that can't be told, which a `default_license_unusable` notice explains.
`list` has the default's name; `null` for none, or with that notice. `license default`:
`null` for none (exit 0, with a `hint` how to set one), `invalid_input` for one that can't
be used; `changed` is `false` when all was so already. After a set, a `hint` says where it counts.
`license edit` and `license remove` fail with `inventory_changed` when the license was
changed or removed during the question: run it again.

## server, site and group

Reads and tests: [server](sites.md#json-of-server), [site](sites.md#json-of-site),
[group](sites.md#json-of-group),
[`server test`, `site test`](sites.md#connection-tests--server-test-site-test-and-add).
The records below are the ones `show` prints (`server`, `site`, `group`).

```text
server add       {ok, added: bool, server, test: <item of `server test`>|null}
server edit      {changed: [field], server}
server remove    {removed: {server: id, sites: [id], groups: [id]}}
server defaults  {defaults, changed: [field]} after a change, {defaults, built_in} else
site add         {ok, added: bool, site, joined: [group id], test: <item of `site test`>|null}
site edit        {changed: [field], site, joined: [group id]}
site remove      {removed: {site: id, groups: [id]}}
site unlock      {ok, site: id, outcome: "no_lock"|"removed"|"already_gone"|"changed"|"not_ours",
                  holder: str|null}
group add        {group}
group edit       {changed: [field], added: [site id], removed: [site id], group}
group remove     {removed: {group: id, sites: [id]}}
```

- `add`: a failed test that is not saved anyway gives `ok: false, added: false`
  and exit 1, the reason in `test.error`; the record is the one asked for, and
  `joined` and its `groups` or `sites` are `[]`; answered no or not asked, the
  document is the same, and why is in the message on stderr. `test` is `null`
  with `--no-test`.
- `changed` has the names of the flags, as `--unset` takes them (`wp-cli`), plus
  `groups` for a site that joined some and `sites` for a group; `[]` when nothing
  changed.
- `group remove`: `sites` are those it listed; they stay in the inventory.
- `server remove`: `groups` are those the removed sites were in.
- `site unlock`: `holder` is the lock shown, `null` for `no_lock`. `changed`
  (another run took the lock, or something wrote to it) and `not_ours` give
  `ok: false` and exit 1, nothing removed. For `changed`, and `not_ours` after a
  replacement, `holder` is the entry there now (`null` if it could not be read),
  and the one shown is the `lock_holder` notice. After an `error` that follows
  the question or `-y`, the lock may already be removed: run it again. A damaged
  lock (no valid token: a disk that filled up, a killed run) is removed only once
  it is over a minute old (two on some servers); before, `error` (`site_locked`),
  as for a lock whose token cannot be read.

## wp

| Command | Document |
|---|---|
| `list` | [sites.md](sites.md#json-of-wp-list) |
| `status`, `is-installed`, `is-active` | [sites.md](sites.md#json-of-wp-status) |
| `install`, `activate`, `deactivate`, `uninstall`, `reset`, `delete`, `ownership`: dry run, result, declined | [sites.md](sites.md#json-of-a-change) |
| `ownership` of an item or row | [sites.md](sites.md#json-of-wp-ownership) |
| `run` | [sites.md](sites.md#json-of-wp-run) |

Dry run and result of `install` also have:

```text
packages: [{plugin: slug, variant: str|null, variant_known: bool|null, version: str|null,
            file: str|null, source: "zip"|"build"}]
source:   {plugin, variants: [id], input, version: str|null,
           cache: "when_possible"|"bypassed"|"never",
           local: {repo_dir, uncommitted: bool}|null, from_repo: "owner/repo"|null,
           license: name|null, container: "yes"|"unless_release"|"no"|"unknown"}|null
build:    {…the fields of `build` above, without operation and output_dir}|null
```

- `source` is the build asked for, `null` with `--zip` only: `variants` and
  `version` as given (`[]` and `null` when not), `input` as in `reference`,
  `cache` `bypassed` with `--no-cache` and `never` with `--repo` or `--from-repo`.
  `license` is the name given to `--license`, once it is found. There is no
  `license_in_zip` notice: the zip is temporary.
  `container` tells whether its commands are to run in a container; `unless_release`: the
  version given is only downloaded if it is a release; `unknown`: the config file, which may
  ask for one, cannot be read (`config_unreadable`). `build.container` tells what became of it.
- `build` is `null` until it finished (dry run, no site needs it). An `aborted` or
  `error` document has the key only after it finished. The `path` of its
  artifacts is `null`: the zips are temporary.
- `file` is the `--zip` path, or a built zip's file name. `file` and `version` are
  `null` until built; `version` also for a zip without a `Version` header.
- `variant_known` is `false` when a zip's variant cannot be told, `null` for a
  plugin without variants; `variant` is then `null`.

## skill, update and uninstall

```text
skill install    {ok, scope: "project"|"global", version, files: [{path, bytes}],
                  targets: [{target: "claude"|"agents", path, outcome: "installed"|"failed",
                             error: str|null}]}
skill uninstall  {ok, scope: "project"|"global",
                  targets: [{target, path, outcome: "removed"|"not_installed"|"failed",
                             error: str|null}]}
update           {ok, current, latest, updated: bool, artifact, bytes,
                  sha256: {expected, actual}|null,
                  skill: {refreshed: [{target, path}], skipped: [{target, path, reason}],
                          error: str|null}|null,
                  error: {code, message, problems}|null}
uninstall        {ok, version, binary, bin_dir_removed: bool, config_dir_kept: path,
                  skills: [{targets: [target], path, outcome: "removed"|"not_installed"|"failed",
                            error: str|null}],
                  error: {code, message, problems}|null}
```

- `skill`: one failed target gives `ok: false` and exit 1; the others are done.
- `update`: fields of steps not reached are `null`, so already up to date is
  `ok: true, updated: false`. A failure after the versions are known keeps them
  (`ok: false`, `error`); before that it is an `error` document. After an update
  `skill` is an object, with empty lists when no global skill is installed. A
  failed refresh does not fail the update: `refreshed: []`, the reason in
  `skill.error`, the command to run in a `hint`.
- `uninstall`: a skill that could not be removed does not fail it; a binary that
  could not be removed does (`ok: false`, `error`), with the skills already
  removed listed. `skills` has the global copies found, `[]` when there are none
  (one in a directory that cannot be accessed is not found); `not_installed` is
  one that went away meanwhile. `config_dir_kept` is always `~/.apvm`, whether or
  not it exists. Images of apvm's that stay in Docker or Podman are a `hint`, also in the
  document of a refused or declined one.

## Help and version

```text
--version  {name: "apvm", version, authors: str}
--help     {help: {command: "apvm cache", requires_subcommand: bool, subcommands: [name], text}}
```

`requires_subcommand: false` with `subcommands` is a command that also runs
alone (`apvm config`). To list every command, follow `subcommands` from
`apvm --help --json`.
