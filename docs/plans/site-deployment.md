# Site deployment — manage WordPress plugins on remote sites

Status: **in progress**: P0 done (verified locally on macOS and Ubuntu clients, and in CI on 2026-10-11); P1 done: P1.1 (2026-10-11, audited 2026-10-12), P1.2–P1.6 (implemented and audited 2026-10-12); done 2026-10-12: P2.1, P2.2, P2.4, P3.1, P3.2, P4.1; done 2026-10-13: P2.3, P3.3, P3.4, P4.2, P4.3. Rewritten 2026-10-09; revisions 2 and 3 (review feedback), 4 (P0 results), 5 (adversarial audit, 2026-10-11), 6 (CI on the branch), 7 (P1.1), 8 (P1.1 audit), 9 (P1.2–P1.5), 10 (P1.2–P1.5 audit), 11 (decisions after P1), 12 (no lost edits from Node) and 13 (P1.6 and its audit), 14 (P2.1, P2.4, P3.1), 15 (P2.2, P3.2, P4.1, and the shared `apvm-process` crate), 16 (P2.3, P3.3 and their audits), 17 (P3.4 and its audits; P4.2 is recorded in its phase) 18 (P4.3), 19 (WordPress user, OPcache note; 2026-11-23) and 20 (P13: QA-site mirror; 2026-11-30). · Target version: **3.4.0** (from 3.3.0) · Author: Sandy Figueroa

---

## TL;DR

- **What:** a new **library crate `apvm-sites`**, used by the CLI, the Node bindings (NAPI) and `apvm-core`.
  - **Inventory:** servers → sites → groups, with one default SSH key and per-server overrides.
  - **Plugin operations:** install (apvm builds, cached or built on demand, or **any zip**), list, **status checks** (is it installed/active, which version/variant), activate, deactivate, uninstall, reset (uninstall but keep the plugin's files; its translations are deleted), delete, and ownership check/fix. They work by slug (or by apvm project, or `--all`), on one site or a batch of sites.
  - **`apvm wp run`:** runs any WP-CLI command on many sites, safely.
- **How it stays safe:** every command runs **plan → confirm → apply → verify → report**. Each step is one WP-CLI process, confirmed by **re-reading WordPress state**; exit codes are never trusted alone. Removal is always **two-phase** (deactivate, verify, then uninstall in a separate process).
- **Variants are managed:** apvm knows which slug each variant installs to and tells pro-de from pro-en on a site.
  - **Free and pro are independent plugins:** each can be installed, activated, uninstalled or reset on its own, and both can be installed or active at the same time (coexistence tests). Nothing is blocked because of a sibling; the plan only notes what BackWPup's own guards will do.
  - **Activating next to an active sibling** switches by default (deactivate the sibling, then activate, as separate processes); `--keep-siblings` keeps both active.
  - **pro-de and pro-en share one folder:** asking for both is an error; `--force` replaces one with the other.
- **Ownership respects owner *and* group:** WP-CLI runs as the plugins directory's owner **and group** (`sudo -n -u <owner> -g <group>`), so `ftpuser:www-data` sites stay `ftpuser:www-data` with the group bits the web server needs. Mismatches are repaired without root (`chgrp`, `chmod g+`); apvm never runs `chown` as root: a foreign owner is reported with the commands an administrator can run (P6.3 audit).
- **WordPress user:** lifecycle commands (and `wp run` by default) pass WP-CLI `--user=<ID>`: the site's `wp_user`, else the lowest-ID administrator (a super admin on multisite), picked fresh on every run and shown before you confirm. `--no-wp-user` opts out; reads never set a user (§6.16).
- **Uploads:** each zip is inspected locally, streamed over SSH into a private **staging dir** (`/tmp/apvm.XXXXXXXXXX`, owned by the identity, `0700`), checksum-verified, installed from there, and always cleaned up.
- **Transport:** system OpenSSH (your `~/.ssh/config`, agent, ProxyJump), multiplexed on Unix. Scripts travel over SSH's stdin, so the remote login shell (bash, zsh, fish, …) never parses them.
- **QA mirror (P13):** a Docker copy of the shared QA site (Ubuntu, nginx, PHP-FPM 8.5, WP-CLI on PHP 8.3, MySQL 8.0, files `www-data` and mostly `0777`), reached over SSH like the harness, so E2E tests need no real site. A read-only, sanitized capture script re-syncs it (§3.7); nothing names the QA host (public repo).
- **Phases:** 52 small ones; libraries first, then the CLI and NAPI front ends in parallel tracks. No new crates.io dependencies.

---

## 0. Change log

### Revision 20 follow-up (P6.3 audit: no root `chown`, 2026-11-30)

| Topic | Change |
|---|---|
| Root rung removed (user decision) | An audit proved on Debian coreutils 9.7 (strace, a real `www-data`) that the guarded root `chown -R -P -h --from` is unsafe: it compares `--from` against a name-based `fstatat`, then `fchownat`s by name (post-order; the top entry by absolute path), so the site's PHP, which can rename inside a group-writable `plugins/`/`wp-content/` (the FTP layout), swaps paths and has root re-own entries outside the plugin (a root-owned directory became `ftpuser:www-data`; another uid's file through a hardlink, which `protected_hardlinks` allows for `g+rw` files). No precondition is atomic with the `chown`. apvm never runs `chown` as root; `RootCommand` is `stat` only; `mirror-root` is accepted but deprecated and acts as `mirror` (§6.8, §3.5, §10) |
| Outcomes | A re-check that cannot be read after a repair → `unknown` (`outcome_unknown`, not in flight); a mismatch before a removal that nothing of the item reached → `blocked` (§6.8, P6.3) |
| busybox | A `find` without `-uid`/`-gid` is detected (`LIST` exit 65): the check before a removal is skipped with a warning (a removal does not need it), other checks fail closed (P6.3) |
| Obligation closed | The constant `sh -c` `LIST` script replaces rev 14's "pipeline statement kind in `statement.rs`" (accepted) |
| Pre-merge recheck | A root identity (`allow_root`) never repairs; the administrator's `chown` is one gated command (`l=$(find … -links +1 -print) && test -z "$l" && chown …`); `find` must work before `-uid` is probed (70 vs 65), the pre-removal skip needs an unsupported owner listing, and unsupported checks give no commands; one precaution wording (stop PHP-FPM or the web server, cron/WP-Cron, FTP/SFTP); harness sudo log `loglinelen=0`, E2E: every root entry is `stat`; `mirror-root` hidden and warned about |

### Revision 20 (QA-site mirror, 2026-11-30)

| Topic | Change |
|---|---|
| Request (user) | A last phase that builds a Docker WordPress site with the shared QA site's environment and configuration, so tests run without a real site |
| Verified (§3.7) | The QA site over SSH with read-only commands (exact list and caveats in §3.7): OS, nginx vhost, PHP-FPM pool and ini, PHP CLI, MySQL, WordPress, plugins, themes, drop-ins, non-secret wp-config constants, WP-CLI, owners and modes, login user, groups, sudo rule shape, sshd options, tools, `/tmp`. No secret value printed or recorded |
| New phase P13 | A `qa` Compose profile of the existing harness (one more service, not a second harness), a sanitized capture script with a `contract.*`-only baseline, a drift check, a CI job; split into P13.1 (image, P0), P13.2 (capture, no phase dependency) and P13.3 (checks, CI; P13.1, P13.2, P4.3) |
| Audit (same day) | The repo is public: the QA host, domain, path and alias are removed (`<qa-site>`, ARG `QA_SITE_PATH`, untracked `.state/qa.env`); §3.7 keeps only what apvm's behavior needs (no exact security-relevant package builds, no other sites). Fixed: CI fails only on `contract.*` drift (versions as major.minor, settings, modes, groups, rule shapes, pinned WordPress/plugin versions), `info.*` (package builds, point release, kernel) is INFO; capture command rules (`--skip-update-check`, no `plugin status`, `config list --fields=name`, sudo only `-l`/`id`/`umask`), exact secret EREs, a sanitized sudo header and fixture tests; akismet, `hello.php` and the 4 themes ship in the 7.2-RC3 core zip (SHA-256 pinned); entrypoint order and idempotent MySQL init; `Host apvm-qa` alias, `--profile qa`, `up --qa` starts only `qa`, `reset qa`, `ssh --qa`, `verify.sh --qa`; CI builds apvm (`APVM_BIN`); PHP-created files are `0644`/`0755` (FPM umask `022`); `timezone_string` empty + `gmt_offset 0`; git-core PPA disabled; sshd values beyond 4 options are defaults; QA ports = base + 1000; the image's existing `ubuntu` user is modified, not added |
| Audit 2 (same day) | Fixed: version values only in `.version` keys (`plugin.<slug>.version`/`.status`; the IPv4 check matched `4.3.4.1`), fixtures for it; `verify.sh --qa` resets through `qa_exec` (its own lock made `harness.sh reset` refuse) and skips the target's table, vars and resets; the health check sends `Host: 127.0.0.1:<port>` (WordPress's canonical redirect), `start_period` 180 s; `qa.identity` spelled out with real flags; `start` reinstalls `/run/sshd`, keys and host keys every time; siteurl recorded as scheme + equals-home; exact PHP packages and `php.*.ext` contract lines; a fixed mode-path list; known_hosts/ssh_config/env rebuilt from running services; computed QA ports exported; `/var/www` `root:root`; permalinks; a scoped no-write check. Decision: the three admin-surface plugins are never named in the repo (optional untracked `qa.plugins.local`), capture takes the slug list; `backwpup-helper` cloned by tag `v1.2.0` and checked by commit SHA, repo URL as a build ARG. Rejected: "every WP-CLI command boots WordPress": `core version`, `core verify-checksums` and `config` are `@when before_wp_load` in 2.12.0 (§3.7 wording made exact) |
| Audit 3 (same day) | Fixed: capture runs WP-CLI as the files' owner (a boot as the login user could create a missing `debug.log` FPM cannot write; QA's is still `www-data:www-data 0644`, last written before the capture); `.version` values `^[0-9][0-9A-Za-z.+:~-]{0,63}$`, no `::`, no 20+ alphanumeric run; DB and salt/license values as never-printed forbidden literals; key = text before the first `=`; `if-absent:` ignores (helper's mode line too); plugin top-level entries from `plugin list --field=file`; P13 split into P13.1–P13.3 (52 phases); `qa/.local/` gitignored and checked; one `APVM_E2E_QA_SITE_PATH`; a no-write proof limited to the login user's files plus `debug.log`; health requires `200`; `install -d` of `upgrade`/`uploads`; `verify.sh` requires `APVM_E2E_SITES` outside `--qa` |
| Audit 4 (same day) | Fixed: forbidden literals in two classes: low-entropy ones (`DB_NAME`, `DB_USER`, hostnames, addresses, siteurl host) match whole tokens only (a short value inside a key, seen on QA, failed every capture), high-entropy ones (`DB_PASSWORD`, the site path, every non-allowlisted constant's value: salts, keys, license constants) match substrings; only shell builtins touch them (no `grep` argv, no fail-open on a leading `-`); stderr names the literal and key, never the value; `hostname -I` addresses added; fixtures for each. Mirror: `debug.log` created `0644 www-data`, `db.php` linked only when absent and asserted, `/run` a tmpfs; `service_running` through `--profile qa`; P13.2 fixes its slug set; `git -C` check-ignore; no-write proof by `@<epoch>`, `debug.log` `stat` line, stdout only; CI results dir outside dot-dirs, shellcheck of `qa/tests/*.sh` |
| Final audit (same day) | Fixed: the non-secret constant allowlist is named (§3.7's constants + `DB_CHARSET`, `DB_COLLATE`, `DB_HOST` as local yes/no); the substring class excludes `DB_NAME`/`DB_USER` (whole-token), which round 4's "every other constant" had pulled back in; a whole-token literal holding a separator moves to the substring class; token splitting under `set -f` with `IFS= read -r` and tab as a separator; fixtures |
| Findings for apvm | The login user is not the owner (identity `www-data:www-data` via sudo); every entry is `0777`, so ownership checks report `o+w` everywhere (D6); WP-CLI runs on PHP 8.3 while the site runs 8.5; the `db.php` drop-in is a symlink; the root filesystem is 85 % full; files apvm creates get the identity's umask (`0002`), PHP's own get `022` |
| Elsewhere | TL;DR, §12, §13, dependency overview, §16 (decision 8) |

### Revision 19 (WordPress user, OPcache note, 2026-11-23)

| Topic | Change |
|---|---|
| Gap found | No WP-CLI call set a WordPress user, so every one ran as user 0. The plan only allowed `--user=…` as a `wp run` override (§6.12) |
| WordPress user (user decision) | New site field `wp_user` (login, email or ID; `false` = none), new §6.16, decision D23, codes `wp_user_missing` / `wp_user_invalid`, phases P4.4–P4.7. If unset, apvm picks the user on every run, in the probe's step W snippet (no extra round trip), and never saves the pick |
| OPcache (user decision) | A PHP-FPM OPcache without timestamp checks keeps serving replaced plugin code, and WP-CLI cannot clear it (its own process). apvm documents this and prints one note after file changes; it never resets caches (D24, §6.4) |
| Verified (§3.6) | WP-CLI 2.12.0 `Fetchers\User`, `Runner.php`; WordPress 7.1.3 `map_meta_cap`, `WP_User::get_role_caps`, `kses_init`; the activation code of BackWPup 5.7.9, WP Rocket 3.24.3, Imagify 2.3.6 |
| Downstream | P5.4 (Node probe result), P6.2 (passes the user, blocks on `wp_user_missing`, `files_changed`), P7.1 (OPcache note), P9.1 (`wp run` default user), P10.1 (super admin), P11 (docs) |

### Revision 18 (P4.3 implementation, 2026-10-13)

| Topic | Change |
|---|---|
| Commands | `apvm server test <ID>…` and `apvm site test [<ID>…] [TARGETS]` (`-s/--site`, `-g/--group`, `--server`, `--all-sites`, `-j/--jobs` 1–32, default 4), both with `--trust-new-host-key` and `--json`; `server add` and `site add` test before saving unless `--no-test` (conflicts with `--trust-new-host-key`). Details: P4.3 Result |
| §5.2 deviation (user approved, 2026-10-14) | `server edit` / `site edit` never connect and take neither `--no-test` nor `--trust-new-host-key` (§5.2 read "the `add` flags except `--no-test`"): an edit of notes must not need SSH; `apvm server test` / `apvm site test` check an edited record |
| Library | `wp::probe::probe_server(transport, timeout)`: the login part of step H alone (ids, names, groups, `$SHELL`, `command -v` of sudo, runuser, the checksum tools and `wp`) for a server without a site; step H's checks now start with that list (`host::login_checks`), read by the same reader |
| P3.3 obligations | `--trust-new-host-key` → `HostKeyPolicy::AcceptNew`; host key notices of every call (failed ones included) are shown (a recorded key as a line, `not_saved` and `refused_certificate` as warnings); remedies per code and kept line (§3.5 table): unknown key → check the fingerprint, then `--trust-new-host-key` (and that a ProxyCommand's own ssh is not reached by it); changed key → `ssh-keygen -R '<name>' [-f <known_hosts>]` (the name ssh printed, or the address of a `CheckHostIP` mismatch), then `--trust-new-host-key`; revoked → investigate, never `ssh-keygen -R`; refused certificate → fix it, never `--trust-new-host-key`; a ProxyCommand's own refusal; `chmod 600` for a key others can read; `chmod go-w` for a group-writable ssh_config; a known_hosts path without `%`; an ssh_config of one's own for a refused system file |
| Save anyway | A failed test on `add` asks `The test failed (<code>). Save <kind> '<id>' anyway? [y/N]`; `y` saves with a warning (exit 0); `n`, or no terminal, saves nothing (exit 1, the test's code, remedy `--no-test`) |
| §4.4/§5.5 deviation (user decision, 2026-10-14) | A declined "save anyway" exits **1**, not 0: §4.4's "declined ⇒ exit 0" is for confirming a planned change, where declining is a choice; here the `add` itself failed (its test), so scripts must see a failure |
| §5.2 deviation (verified 2026-10-14) | `server test` reports where `sudo` is but never runs it (§5.2 read "SSH, login user, groups, sudo"): a server has no identity, and the only meaningful sudo check is the exact per-site shape `sudo -n -u U [-g G]` (§6.2; `sudo -l` misreports password rules, §3.5), which `site test` runs; a `sudo -n true` would test a root grant apvm does not require and log a refusal on correctly configured servers |
| Carried (P2.1/P2.2) | Target locations are mapped to what the user typed: `sites[i]` → `<ID>` or `--site`, `groups[i]` → `--group`, `servers[i]` → `--server`, `all_sites` → `--all-sites` |
| Audit (P4.3, 2026-10-13) | Findings fixed (low): a changed key of a host whose name holds "revoked" (`Host key for revoked-db… has changed`) got the revoked-key remedy (investigate, never `ssh-keygen -R`) and no way forward: now only ssh's two revocation phrases (` was revoked and you have requested strict checking`, ` revoked by file `) count; `server test`'s 60 s covered the connection too when it is not shared (jump hosts, `--no-multiplex`, Windows), so an allowed `--connect-timeout 70` to a silent host ended as `timeout` ("try again") at 60 s instead of `ssh_timeout` at 70 s (verified with 10.3p1): now 60 s plus the connect timeout of the server and each jump host; `server.rs`/`site.rs` each had a copy of the failed-tests summary (now `remote::failed_tests`). Tests: an E2E test with connections shared (the CLI's default; the others pass `multiplex: false`): a new key recorded by the master's starter is reported once, both sites ride the master, `~/.apvm/ssh-mux` is `0700`. Details: P4.3 "Audit" |

### Revision 17 (P3.4 implementation, 2026-10-13)

| Topic | Change |
|---|---|
| Multiplexing | §6.1 item 9 rewritten from verified facts: the socket path limit is 86 bytes on macOS and 90 on Linux (not "100"), names carry an 8-character tag of the whole configuration before `%C`, the control directory must be private and hold a socket, and every reason for it to be off is reported, never an error. Details: P3.4 Result |
| Per-server limit | `ServerLimits` (4 per inventory server, shared through `SshOptions`), §6.1 item 10 |
| Audit round 5 (P3.4) | A master is looked for by connecting to its socket (its hello), not `ssh -O check`, which a slow ssh_config delayed; lows. Details: P3.4 Result "Audit round 5" |
| Audit round 4 (P3.4) | A stuck master is bypassed and its socket removed when `-O check` gets no answer (before 9.6 calls hung); a starter that lost a race is stopped on ssh's line; process-wide gates; `-G` as for a call and for a master (`Match command`). Details: P3.4 Result "Audit round 4" |
| Audit round 3 (P3.4) | Only direct connections are shared: ssh hides a jump host's or ProxyCommand's messages from a `ControlPersist` start (high); the starter is `-N` (medium); calls waiting on a failed start share it (medium); lows. Details: P3.4 Result "Audit round 3" |
| Audit round 2 (P3.4) | Calls never become masters: a starter of their own does, so killing a timed-out call cannot cut the calls riding the master (high); shared keep-alives 10 s × 3 (medium); a stopped master's socket is removed (medium); lows. Details: P3.4 Result "Audit round 2" |
| Audit (P3.4) | A dead master stalled calls 75 s: shared connections now use 5 s × 3 keep-alives and `ControlPersist 15s`, and a call that timed out before its script stops its master (`ssh -O stop`); stopped-master and dead-master lines are classifier noise; opt-in `/tmp/apvm-mux-<uid>` for a too-long control directory; ancestors checked; `SshOptions` loses `PartialEq`. Details: P3.4 Result "Audit" |

### Revision 16 (P2.3 and P3.3 implementation and audits, 2026-10-13)

Every fact below was verified with OpenSSH 10.3p1 (macOS), 9.6p1 (Ubuntu 24.04) and 10.0p2 (Debian 13) clients against the harness; the audit added 7.6p1 (Ubuntu 18.04, the plan's oldest client) and 8.2p1 (Ubuntu 20.04), the second audit 8.7p1 (Fedora 35), 8.9p1 (Ubuntu 22.04), 9.2p1 (Debian 12) and 10.6p1 (Alpine edge), with the whole Rust E2E suite on all eight Linux clients; the third audit re-checked what its fixes rely on with 7.6p1, 8.2p1, 9.2p1, 9.6p1, 10.0p2 and 10.3p1, the fourth with 7.6p1, 8.2p1, 9.2p1, 9.6p1 and 10.3p1, and added 10.5p1 (openSUSE Tumbleweed, the whole Rust E2E suite as a non-root user); the fifth captured every new classifier sample with 7.6p1, 8.2p1, 9.6p1, 10.0p2 (Debian 13, and Alpine 3.22's musl build) and 10.3p1 against a lab sshd 10.0p2 (host certificates, `DisableForwarding yes`, `MaxSessions 0`) and fake servers, and compared the generated file with plain ssh on Debian 13, Ubuntu 24.04, Fedora (10.2p1), AlmaLinux 8 (8.0p1) and 9 (9.9p1), Alpine 3.22, Arch (10.6p1), openSUSE Tumbleweed (10.5p1), nixpkgs (10.5p1) and macOS; the sixth recaptured every class (33 failure scenarios, a lab sshd 10.0p2 and fake servers) and a server's login banner with 7.6p1, 8.2p1, 8.9p1, 9.2p1, 9.6p1, 10.0p2 (glibc and musl) and 10.6p1, and ran the Rust E2E suite with 10.3p1 (§3.5 "Verified in P3.3", "Classification table").

| Topic | Change |
|---|---|
| Jump hosts (rev 8 obligation) | **Decision: every option goes into a generated `-F` file; apvm does not chain hops itself.** ssh runs a jump host as `exec <argv0> -l U -p P [-J rest] -F <file> [-v] -W '[%h]:%p' <hop>` through the user's shell: `-F` is the only channel. With `-o`/`-i` alone the hop used `~/.ssh/known_hosts` and the default key, and prompted on a terminal despite `BatchMode`; with the generated file it used only that file, never prompted, and `accept-new` recorded both keys there. Chaining hops would nest ProxyCommands (quotes inside quotes through the local shell, whose rules differ in fish and tcsh) and would still leave a ProxyJump from ssh_config unprotected; the file covers both |
| Generated file | Top level (so it wins and reaches every hop): `BatchMode yes`, `StrictHostKeyChecking yes`/`accept-new`, `UserKnownHostsFile`, `IdentityFile` + `IdentitiesOnly yes` (when set), `ConnectTimeout`, `ServerAliveInterval 15`, `ServerAliveCountMax 4`, `LogLevel INFO`, `RequestTTY no`, `RemoteCommand none`, `ControlMaster no` + `ControlPath none` (with multiplexing on, P3.4's lines in their place: a call's `ControlMaster no` + `ControlPath`, its master starter's (`-N`) `ControlMaster auto` + `ControlPath` + `ControlPersist 15s`, and keep-alives 10 s × 3 for both; §6.1 item 9), `ForwardAgent no`, `ForwardX11 no`, `ClearAllForwardings yes`, `PermitLocalCommand no`, `Tunnel no`, `AddKeysToAgent no` (audit 2); when the client knows them (the keywords `ssh -F none -G` prints; older clients refuse unknown options), `SessionType default`, `StdinNull no`, `ForkAfterAuthentication no` (8.7+) and `ChannelTimeout none` (9.6+: 9.2 added only sshd's, audit 2) (audit: from an ssh_config they hang the call, drop the script, detach ssh from apvm, or kill a silent command); then `Include` of the inventory's `ssh_config_file` alone (what `ssh -F` reads), else `~/.ssh/config` and the system `ssh_config`; last, for ssh's own known_hosts files, ssh's own default `UpdateHostKeys yes` when the client has it (8.5+, audit 5). `ssh -T -F none -G` runs once per transport, always, in a private directory like a call (audit 2; `-T` audit 5): the system file sits next to the compiled-in `globalknownhostsfile` (`-F` makes ssh skip it, so apvm includes it). Only `-l`, `-p` and `-J` go on the command line: ssh keeps them from hops (a jump list in the file would make every hop jump again) |
| File safety | `apvm-ssh.conf`, `0600`, created exclusively in a new private directory (`0700`, random name) in the temporary directory, both deleted when the call ends (exit, timeout, error, dropped future); ssh runs in that directory and gets the file's absolute path when it is shell-literal, else the bare name, so the `-F` value pasted into a hop's shell command is literal whatever `TMPDIR` or a Windows user name holds (a relative `-F` reaches the hop, verified). Absolute first (audit 2): the hop's command runs through the user's `$SHELL`, which reads a startup file first (zsh's `.zshenv`, fish's `config.fish`, bash's `BASH_ENV`), and one that changes directory made a relative `-F` miss (`Can't open user config file`, verified). The directory is private (audit): ssh, a hop's `exec ssh …`, and an ssh_config's `ProxyCommand`/`Match exec` resolve a relative `PATH` entry there (`PATH=:/usr/bin`: an empty entry is the current directory), and in a shared `/tmp` another user's planted `ssh` ran (verified). The ssh program's path is pasted too: it must be shell-literal after `~` expansion |
| known_hosts (T6) | Always apvm's: the inventory's `known_hosts_file`, else `~/.ssh/known_hosts ~/.ssh/known_hosts2`; a `UserKnownHostsFile` from ssh_config no longer applies (an ssh_config can still add trusted keys with `GlobalKnownHostsFile`, `KnownHostsCommand` or `VerifyHostKeyDNS`, never turn checking off) (NetBird's system config, for one, sets `/dev/null` with `StrictHostKeyChecking no` for its hosts). At use, in both modes, a file that exists but is not regular is refused (a link to `/dev/null`); with `accept-new`, also a file or (when it does not exist yet) a directory this user cannot write, or a missing directory: ssh "permanently adds" to `/dev/null`, or fails to add, and runs the command either way |
| Local paths | apvm expands `~` with the home it is given (else `HOME`) and writes absolute paths: ssh takes `~` from the password database, ignores `HOME`, and reads a relative `Include` from `~/.ssh`. Paths are double-quoted (spaces, `#`, `'`, `=` stay literal); `%` is doubled in `IdentityFile`; `"`, control characters, `\` (Unix), `${` (expanded in key paths), `%` in known_hosts paths (audit: ssh before 8.4 reads `%%` there literally, so no spelling works on every version) and `Include` patterns are refused (`invalid_input`); Windows paths get `/`. `IdentityFile` adds up: ssh_config's own keys are offered after the inventory's |
| `ssh_config_file` | Must exist (a missing `Include` is silent, so another host could be reached) and must not be writable by group or others nor belong to another user: ssh refuses to `Include` such a file, though `ssh -F` reads it |
| Classification | `remote::classify` (exit 255 only), phrases from stderr of the five clients, jump-host failures included (audit: `ssh_exchange_identification:`, 7.6p1's name for the banner phase, is unreachable, not a lost connection). New codes: `ssh_connection_lost` (exit 255 after the script printed its nonce, `Execution::script_started()`: never an auth or host-key class) and `ssh_failed` (unrecognized; the last line is kept). `host_key_notices` lists keys `accept-new` recorded (as ssh names them: `name,address` before 8.5, whose `CheckHostIP` default is `yes`), and an unsaved one. ssh ends its own lines with CR LF, a remote command's end with LF. Noise also: OpenSSH 10.1's three-line warning about a key exchange that is not post-quantum (audit 2: alone in a lost session's stderr, it was kept as the explanation) |
| Environment, errors (P3.2 obligations) | ssh gets apvm's environment minus `GITHUB_TOKEN`/`GH_TOKEN`, plus `LC_ALL=C` and `SSH_ASKPASS_REQUIRE=never` (audit 2: an ssh a user's ProxyCommand starts inherits it and opens no ssh-askpass dialog, 8.4+, verified). A spawn `NotFound`/`PermissionDenied` is `ssh_missing`, and so is a program that cannot report its defaults with `-G` |
| E2E | verify.sh: `ssh.jump-host-options`, `ssh.jump-host-shell-startup`, `ssh.jump-host-isolation`, `ssh.known-hosts-persistence`, `ssh.generated-config-rules`, `ssh.agent-isolation`, `ssh.system-config-include` (checks needing a client home of their own run the target's client as a throwaway user). `crates/sites/tests/ssh_e2e.rs` runs the transport against the harness, in CI's `e2e-sites` job (which fails, not skips, when `harness.sh env` fails) |
| `apvm group` (P2.3) | Implemented in parallel with P3.3 in a separate worktree; two fresh adversarial audits (no high or medium finding). §5.2 gains `group edit --unset notes` (an empty `--notes` is refused, so notes could not be cleared); unknown sites are checked under the lock after the group's own checks; the unknown-group remedy is `'apvm group list' shows the groups` everywhere. Details: P2.3 Result |
| Audit (2026-10-13) | Findings fixed: an ssh_config's `SessionType`/`StdinNull`/`ForkAfterAuthentication`/`ChannelTimeout` could take the session away (now pinned when the client knows them); the generated file's shared directory let a relative `PATH` entry run a planted program (now a private directory per call); `%%` in `UserKnownHostsFile` is literal before 8.4 (now `%` refused there); `ssh_exchange_identification:` was a lost connection; CI's E2E step skipped silently if `harness.sh env` failed; docs overstated "the inventory's key only" and "apvm's known_hosts only". The generated-file design itself held on 7.6p1 and 8.2p1 (quoting, hops reading `-F`, strict checking reaching them) |
| Audit 2 (2026-10-13) | Findings fixed: an ssh_config's `AddKeysToAgent yes` put the inventory's key into the user's agent for good, and `ask`/`confirm` open ssh-askpass whatever `BatchMode` says (now `AddKeysToAgent no`, valid 7.6p1–10.6p1, first value wins); a shell startup file that changes directory broke every jump host (now the absolute `-F` path when shell-literal); `-G` ran in apvm's directory, so a relative `PATH` entry could probe another ssh than the calls run (now a private directory); a user's ProxyCommand ssh could open ssh-askpass (now `SSH_ASKPASS_REQUIRE=never`); OpenSSH 10.1's post-quantum warning was taken as a failure's line; `ChannelTimeout` is a 9.6 client option, not 9.2 (docs); the missing-directory refusal now names the directory and the fix. Evaluated and kept: ssh shares apvm's session (Ctrl+C must reach it; apvm has no signal handling to forward it), so a ProxyCommand's ssh can still ask on the terminal; `SendEnv`/`SetEnv`/`UpdateHostKeys`/`KnownHostsCommand`/providers stay the user's (below). Tests: the Rust E2E suite now covers the session pins on the oldest clients that accept them (8.7p1, ChannelTimeout 9.6p1) and runs on eight Linux clients |
| Audit 3 (2026-10-13) | Findings fixed: **the system ssh_config** (included without `ssh_config_file`) failed every call where plain ssh works: ssh reads it unchecked on its own, but checks any included file, so one owned by another user (a Homebrew install of another account) or one its group may write gave `Bad owner or permissions`, and one this user cannot read gave `Can't open user config file` (plain ssh skips it); now a default file this user cannot read is left out (as ssh skips it, `~/.ssh/config` too), and a system file ssh would refuse is refused before ssh runs, `invalid_input` at `ssh_config_file`, with what to do (silently skipping it could change the host or options used); **the bare-name fallback** still broke jump hosts under a shell startup that changes directory whenever the temporary directory's path was not shell-literal (a `TMPDIR` with a space): the private directory now goes in `/tmp` then (Unix, when root's and sticky, so it stays private), and only a configured directory or a Windows temporary directory with a space still gets the bare name (10.3p1, `TMPDIR` with a space, a jump host, `BASH_ENV` running `cd /`: `Can't open user config file apvm-ssh.conf` before, the call runs after); **a key file others can read** read as a bare `Permission denied (publickey)`: the classifier now keeps `Permissions 0644 for '…' are too open.` as the line of an `ssh_auth_failed` (refusing such a file up front would break the agent case); ssh's defaults are now cached per program (a relative `binary` after apvm changed directory got another program's pinned options); the include check uses the real user id, as ssh does. Evaluated and kept: a ProxyCommand's ssh can still prompt on the terminal: dropping the controlling terminal without a new session (`TIOCNOTTY`) keeps Ctrl+C on Linux but loses it on macOS, where the terminal signals only processes that still have it (verified on a pty), and a new session loses it everywhere; `shell_literal`'s set (`[A-Za-z0-9._/:+-]`) is literal in sh, bash, dash, zsh, fish, tcsh and csh (none of `~`, `!`, `{}`, `*?[]`, a leading `=`, `#`, `^`, `%` or non-ASCII; a word of every allowed character came back unchanged from each `-c`, in the target). Re-verified audit 2's fixes (`AddKeysToAgent no`, the absolute `-F`, `-G` in a private directory, `SSH_ASKPASS_REQUIRE=never`, the post-quantum lines in the 10.3p1 binary, `ChannelTimeout` refused by 9.2p1 and printed by 9.6p1's `-G`, the 7.6/8.2 E2E assertions) |
| Audit 4 (2026-10-13) | Findings fixed: **openSUSE's system ssh_config** (medium) was silently left out: Tumbleweed ships it as `/usr/etc/ssh/ssh_config`, with none in `/etc/ssh`, and its ssh reads that copy when `/etc/ssh/ssh_config` does not exist (a dangling link counts as missing; an existing, even unreadable, one wins), so apvm's `Include` of the missing `/etc` file was silent and dropped the whole system configuration, `/etc/ssh/ssh_config.d/*.conf` drop-ins included (an admin's `Host` alias resolved by plain ssh was not by apvm: `hostname apvm-alias` with the generated include, `hostname target` with ssh alone, 10.5p1); now the vendor copy under `/usr` is included when the system file does not exist and it does (the call through the alias runs, 10.5p1); **a host key that differs from the one known for the server's address** (medium) read as `ssh_host_key_unknown` (its last line is the generic `Host key verification failed.`), whose remedy, `--trust-new-host-key`, cannot help (refused with `accept-new` too) and is wrong for a possible spoofing: with `CheckHostIP yes` (the default before 8.5, an ssh_config's choice after) it is now `ssh_host_key_changed`, kept line `Warning: the ECDSA host key for 'target' differs from the key for the IP address '172.19.0.3'` (7.6p1, 8.2p1, 9.6p1); likewise **a key the user marked revoked** (`@revoked` in known_hosts: `… was revoked and you have requested strict checking.`, 7.6p1, 8.2p1, 10.3p1, strict and accept-new; `RevokedHostKeys`: `Host key … revoked by file …`, 10.3p1) (low); the harness check `ssh.system-config-include` kept its backup in `/tmp/apvm-e2e-*`, which `harness.sh reset` deletes, and overwrote a stale one, so a run killed before its cleanup left the target's `/etc/ssh/ssh_config` changed for good (now the backup is `/etc/ssh/ssh_config.apvm-e2e-orig`, restored first when present; reproduced in a 9.6p1 and a 9.2p1 container) (low); two `fake-ssh` tests read this machine's `/etc/ssh/ssh_config` (refused on a machine whose file its group may write, another file on openSUSE now): they use the `-sysconf` link (low); `fake-ssh` listed its directory with `for entry in .* *`, and where `/bin/sh` is bash 5.2+ (openSUSE's 5.3, verified: `globskipdots` keeps `.*` from matching `.` and `..`) an unmatched `.*` stays literal, so the directory check failed (now skipped like an unmatched `*`) (low); docs said only a configured or a Windows temporary directory gets the bare name (also a Unix `/tmp` that is not root's and sticky) (low). Evaluated and kept: the include rule matches OpenSSH's `readconf.c` exactly on 7.6p1–10.2p1 (`(uid != 0 && uid != getuid()) \|\| (mode & 022)`, `fstat` of the opened file so links are followed, no check of parent directories; an `Include` is a `glob(…, GLOB_TILDE)`, so a path component this user cannot search, or one that is a file, matches nothing and is silent, as apvm keeps it; an existing file that cannot be opened fails the call, as apvm leaves it out); `access(2)` uses the real user id and ssh's `fopen` the effective one (the same for apvm, which is never set-user-ID); a file that becomes unreadable between apvm's check and ssh's read fails the call (`Can't open user config file`, `ssh_failed`), one that becomes readable stays out, as a call a moment earlier would have; the `/tmp` fallback is sound (a random name created with an exclusive `mkdir` at `0700`, so a planted name or link is skipped; a sticky root directory keeps others from renaming it; macOS's `/tmp` link is root's and its target `/private/tmp` root's and sticky; the mode only loses bits to the umask); the temporary directory itself is trusted, as by every program (documented); the classifier's `are too open.` line only explains an `ssh_auth_failed` (exit 255 before the nonce) and is escaped (`printable`); the `-G` cache is one entry per transport, keyed by the program as given (absolute unless a bare name), re-read uncached for another program: a bare `ssh` that `PATH` resolves to another program later keeps the first one's pins (low, documented); `-G` prints `Pseudo-terminal will not be allocated…` on stderr (stdin is not a terminal; ignored on success); the default-config E2E reads this machine's system file (read only; its known_hosts, key and home are the sandbox's) |
| Audit 5 (2026-10-13) | Systematic: every message the client prints at `INFO` or above before exiting 255 (connection, host key, authentication, session and channel setup; `sshconnect.c`, `sshconnect2.c`, `ssh.c`, `readconf.c`, `clientloop.c`, `packet.c`, `kex.c`, `channels.c`, `sshkey.c` at 7.6p1, 8.2p1, 8.9p1, 9.6p1 and 10.6p1, the banner-phase boundaries at 7.9p1, 8.0p1, 9.0p1–9.5p1), each mapped to a class (§3.5 "Classification table"), and the generated file against plain ssh on ten platforms (§3.5). Findings fixed: **a host certificate an `@cert-authority` line rejects** (medium) read as `ssh_host_key_unknown`: ssh prints `Certificate invalid: name is not a listed principal` (or `…: expired`), retries the certificate's plain key, which is new (`No ED25519 host key is known …`), so the remedy `--trust-new-host-key` would bypass the CA: with `accept-new` the call ran (exit 0) and the plain key was recorded next to the `@cert-authority` line (7.6p1, 8.2p1, 9.6p1, 10.0p2, 10.3p1); now `ssh_failed` with the certificate line, and `host_key_notices().refused_certificate` reports it on a call that ran; **a bare `Host key verification failed.`** (a ProxyCommand's own ssh asking nobody) and **an unreadable `RevokedHostKeys` file** (`Error checking host key … in revoked keys file …`) (medium) read as `ssh_host_key_unknown`, whose remedy cannot reach the one and is wrong for the other: now `ssh_failed` with that line (`ssh_host_key_unknown` needs `No … host key is known for …`, the one strict-checking message, the hop's included); **ssh's `UpdateHostKeys` default** (low) was lost: plain ssh 8.5+ turns it on when it uses its own known_hosts files, and records the other host keys a server proves with the known one, but naming the files (as apvm must) turns it off (`ssh -G`: `updatehostkeys true` alone, `false` with the generated file, on every 8.5+ client; with the harness, plain ssh learned the target's ECDSA and RSA keys, apvm's call did not), so a server's announced key rotation would have read as `ssh_host_key_changed` for apvm only; now, when the inventory names no `known_hosts_file` and `-F none -G` prints `updatehostkeys true`, the file ends with `UpdateHostKeys yes` after the includes (theirs wins, first value; E2E: three keys recorded, 10.3p1); **specific failures read as `ssh_failed` or with a useless line** (low): any other `ssh: connect to host …` error (musl's `Network unreachable` and `Host is unreachable`, macOS's `Address family not supported by protocol family`, `Host is down`, `Permission denied`), an SSH-1 server (`Protocol major versions differ: 2 vs. 1`), a banner ssh cannot read (`Bad remote protocol version identification`, 9.6+'s `banner exchange: …`), a reset during the handshake (`Connection reset by <ip> port <n>`) are now `ssh_unreachable`; a hop that forwards nothing (`channel 0: open failed: administratively prohibited: open failed`, `stdio forwarding failed`) was `ssh_failed` on 9.6+ and `ssh_unreachable` with `…_exchange_identification: Connection closed by remote host` on 7.6/8.2: now `ssh_unreachable` with the channel line on all; a server that opens no session (`MaxSessions 0`: `channel 0: open failed: connect failed: open failed`, no hop) read as `ssh_unreachable` through the hop phrase: now `ssh_failed`; an unrecognized failure kept `…: terminating, 1 bad configuration options` (the line that names the option came before; a `Received disconnect … : <reason>` likewise before `Disconnected from …`): now the last line that is more than a summary; a key file ssh cannot load kept the bare refusal: now `Load key "…": invalid format` / `…: error in libcrypto` (9.6p1+ on Linux); an ssh_config option the build lacks (`Unsupported option "…"`, printed on every call), a missing ssh_config key file (`no such identity: …`) and 10.6's rekey post-quantum warning are noise; on 7.6p1–9.4p1 the banner line ssh prints after a jump host or ProxyCommand ended no longer hides the hop's own line, so every version classifies a hop failure alike; **`-F none -G` prints `Pseudo-terminal will not be allocated because stdin is not a terminal.` before its output** (low; seen on eight clients, 8.0p1 to 10.6p1), so a failing `-G` would have shown it as its error: now `-T` (empty stderr on every client) and the line is skipped as noise; **Debian's and Ubuntu's include rule** (low): their ssh (`user-group-modes` patch) includes a file of the user's that only its private group may write (`0664` included, `0666` refused; 9.6p1 Ubuntu, 10.0p2 Debian; Fedora, AlmaLinux, Alpine, Arch and openSUSE refuse it), so the refusal's "ssh refuses to read it" was false there: the message now says OpenSSH refuses to include such a file, apvm keeps upstream's rule (it cannot tell a patched ssh; `chmod go-w` fixes it), and `ssh.system-config-include` asserts Debian's behavior; the vendor fallback computed a `/usr` copy for any build's directory (`/usr/opt/homebrew/etc/ssh/ssh_config`, which no ssh reads) (low): now only `/etc/ssh/ssh_config` → `/usr/etc/ssh/ssh_config` (the only vendor path in any binary checked); hardening: the host key classes now need ssh's `Host key verification failed.` line, so a login banner (printed among ssh's lines once the host key passed) that quotes a host key phrase cannot make a refused login one. Evaluated and kept: every platform's system ssh_config is next to the compiled-in `globalknownhostsfile` (`SSHDIR`, binary strings), every shipped `Include` is absolute, every included file is root's and not group- or other-writable (Debian/Ubuntu/Alpine drop-ins, Fedora's and AlmaLinux's crypto-policies link `50-redhat.conf` → `/usr/share/crypto-policies/DEFAULT/openssh.txt` inside `Match final all`, Arch's relative link to systemd's `20-systemd-ssh-proxy.conf`, macOS's `crypto.conf` link, nixpkgs' store files `0444`), `Match final` blocks give identical `-G` output, a user alias and a system drop-in alias resolve through the generated file everywhere, and the only other `-G` differences are the pinned options (`remoteforward` dropped by `ClearAllForwardings`, macOS); `ssh_failed`, not a new code, for host key refusals no class names (the line tells, P4.3 adds the remedy); a login banner or a remote startup file's stderr before the nonce can still hold phrases of the other classes (documented); `Connection closed by <ip> port <n>` during authentication (a server's `LoginGraceTime`) reads as `ssh_unreachable`; `UpdateHostKeys yes` is appended also when an ssh_config sets `VerifyHostKeyDNS yes` (plain ssh's default is then off; keys are still only recorded when proven by the known one); FreeBSD by source only (`SSHDIR` for both files; base `ssh_config` has no `Include`), Homebrew not installed here, NixOS not run (nixpkgs' binary and store modes checked) |
| Audit 6 (2026-10-13) | Findings fixed: **a server's login banner, or a remote startup file's stderr, decided the class** (medium): the classifier took the first class any line held, so text ssh relays from the server before its own last message counted like ssh's; a banner quoting `REMOTE HOST IDENTIFICATION HAS CHANGED` and `Host key verification failed.` (audit 5's gate needed that line anywhere) made a refused login, or a connection the server closed during authentication, `ssh_host_key_changed`, whose P4.3 remedy is `ssh-keygen -R` (real: sshd 10.0p2 `Banner`, clients 7.6p1, 8.2p1, 9.6p1, 10.0p2 glibc and musl, 10.6p1), and a banner that says "Idle sessions are timed out" made a close during authentication or a lost session `ssh_timeout`. **Now the cause is ssh's last message**: ssh stops at its first fatal error and ends every message it logs with `\r\n` (`log.c`, 7.6p1–10.6p1, Win32-OpenSSH), while relayed text ends as the server wrote it (`\n` in every capture), so the last line ending with `\r\n` (summaries skipped) decides and earlier lines only refine it: a jump host's channel refusal before `stdio forwarding failed` (now also `ssh_timeout` when it says `timed out`), the lines before ssh's closing `Host key verification failed.` (matched as the whole line), a refused login's `are too open.`/`Load key` line (ssh's own lines only), a run of one class's messages for the most telling line, and 7.6p1's multi-line `Bad remote protocol version identification` by its first line; with no message of ssh's (a remote shell that printed and exited 255 before the nonce) the failure is `ssh_failed` with the last line as text. `host_key_notices` reads ssh's own lines only, so a remote command copying `Warning: Permanently added …` reports nothing (low). Every one of the 62 samples keeps its class and line; recaptured on eight clients, 33 scenarios each, all as the table (§3.5). Tests: the banner samples (real), orders ssh cannot print (constructed), the `\r\n` gating, the whole-line refusal, a hop timeout; each new rule fails its test when reverted (mutation-checked), and so does each audit-5 rule (the bare refusal, certificates, the host key gate, `Connection reset by` at line start, summaries, the trailing banner line, `no such identity` and `Unsupported option` noise, `-T`, `updatehostkeys`, the vendor path, the trailing `UpdateHostKeys yes`). Changed test expectations: `the_most_specific_class_wins_whatever_the_order_of_lines` is now `sshs_last_message_decides_whatever_came_before_it` (same assertions; the old name described the replaced rule), and `every_class_has_its_code_and_sentence` checks the two new tables instead of one. Verified, kept: `-T` on `-G` (accepted, exit 0, empty stderr, output differing only in `requesttty`, 7.6p1–10.6p1; 7.6p1 also prints the pseudo-terminal line without it); `updatehostkeys` from `-F none -G` is `false` on 7.6p1 and 8.2p1 (no line appended) and `true` on 8.9p1–10.6p1; with `known_hosts_file` set no line is appended, as plain ssh with a named file; the line is top level after the includes (an `Include` restores the including file's `Match` state), so it reaches hops as plain ssh's default does, and an included `UpdateHostKeys no` wins. Evaluated and kept (low, documented): an ssh_config's `UpdateHostKeys` that applies only in ssh's final pass (`Match final`, or a `Host` block for a canonicalized name) loses to apvm's line, read in the first pass (`-G`: plain `false`, generated `true`); wrapping the line in `Match final` would fix that but forces a final pass, which re-matches every `Host` block against the `Hostname` (`-G` through an alias: `User admin` from a `Host <address>` block plain ssh does not apply), and a per-transport `-G` with the user's files would run their `Match exec` commands once more; with `VerifyHostKeyDNS yes` and a key found in secure DNS ssh skips known_hosts (`verify_host_key`), so apvm's line records the server's proven keys where plain ssh would not; a user's ProxyCommand ssh with its own `StrictHostKeyChecking yes` prints what a ProxyJump hop prints for an unknown key (`ssh_host_key_unknown`, whose remedy cannot reach it); `Connection closed by <ip> port <n>` during authentication stays `ssh_unreachable` (only a banner, which apvm does not read, would tell). During this audit the worktree's `target/` (its scratch files included) was deleted from outside it while the volume was full; the build, the eight-client recapture and the banner captures were redone afterwards |

### Revision 15 (P2.2, P3.2 and P4.1 implementation and audits, shared process crate, 2026-10-12)

Three workers implemented the phases in parallel in separate worktrees; each phase then went through fresh adversarial audits and fix rounds until no high or medium finding remained (P2.2: 2 rounds, P3.2: 3, P4.1: 4).

| Topic | Change |
|---|---|
| Shared process crate (user decision) | Core's `process.rs` moved into a new leaf crate `apvm-process` (`crates/process`, no `apvm-*` dependencies). Core re-exports `ProcessScope`; sites spawns only through it, so every transport child is recorded in the caller's `ProcessScope` and napi's teardown kills it at `process.exit()` (the ported copy in sites could not). D1 now allows exactly this one apvm dependency in sites (a test guards the manifest, section by section). Fixes made once: a failed `wait` no longer lets tokio signal a possibly reused PID; on Linux the held child is pinned by a pidfd (§6.1, §8) |
| Framing (P3.2) | The nonce line is printed after a newline (`printf '\n%s\n'`): login noise without a final newline made every call fail. `payload()` is an error for a missing nonce, a capped stdout and an interrupted call (timeout, transport loss, signal), never a shorter payload (§6.1) |
| Uploads (P3.2) | Files are opened `O_NONBLOCK` and type-checked on the handle, so a FIFO swapped in cannot hang a call; a bad path is `invalid_input` |
| WP-CLI lookups (P4.1) | Verified against WP-CLI 2.12.0: `plugin list` hides a regular plugin behind a same-named must-use plugin or drop-in and prints `null` for non-UTF-8 file names, while the fetcher can still act on both; WP-CLI renames plugins whose names repeat. Lookups follow the fetcher's file rules, report `Shadowed`/`Unreadable` (resolved by a constant `REGULAR_PLUGINS` read), and lifecycle commands take a `Resolved` plugin, so "apvm resolved X, WP-CLI acted on Y" cannot be built. `--no-load` skips by WP-CLI's plugin name |
| Boot check (P4.1) | Exit 0 with empty output, HTML or extra lines is a failed boot (a plugin printing a page and exiting returned 0). A changed siteurl is a warning, not a failure (force-https, domain mapping) |
| `reset` (P4.1) | `uninstall --skip-delete` deletes translation files: `reset` changes files and is blocked under `DISALLOW_FILE_MODS` (§6.7, P7.3) |
| Site CLI (P2.2) | `apvm site`; `server` moved onto shared field-table and removal modules with byte-identical output; `auto`/`login` keywords in any letter case (an inventory holding such a value is now invalid on load) |
| Process | A P3.2 fixer ran 24 busy loops to test under CPU load and froze the user's machine; agent prompts now forbid load generators and require cleaning up background and stopped processes |

### Revision 14 (P2.1, P2.4 and P3.1 implementation and audits, 2026-10-12)

Three workers implemented the phases in parallel; two fresh auditors per phase, fixes, then a fresh re-audit of each phase's fixes.

| Topic | Change |
|---|---|
| Script framing (P3.1) | Every script is one brace group `{ … }` whose first command is `LC_ALL=C; export LC_ALL` (was: nonce first, no group). A stdin script cut short at its end ran its partial last command (a `search-replace` lost its trailing `--dry-run`); now it is a syntax error that runs nothing, tested by cutting at every byte. Multi-statement bodies come from typed `Statement`s (`remote/statement.rs`) and one `frame()` (§6.1) |
| Numeric ids (P3.1) | GNU chown, chgrp and find read a bare number as a user/group *name* first: a user named `1001` defeated the chown guards. Ids are rendered `+uid:+gid`; §6.8 uses `find -uid/-gid` and `chgrp +gid` |
| Root (P3.1) | Root commands run under `sudo -n -u root --` (a sudoers `runas_default` changed the user). Root `stat` prints one value per line (`%u %g %a %F %U %G`, names last) and does not follow links: anything but `directory` is refused, since root cannot `realpath` (§6.2) |
| Hermetic WP-CLI (P3.1) | `env -u` removes the 18 environment variables that make WP-CLI 2.12 or PHP load code or run programs (`WP_CLI_REQUIRE`, `WP_CLI_EARLY_REQUIRE`, `PHPRC`, `EDITOR`, …; verified in the 2.12.0 phar), and `PAGER=cat`. Login and `runuser` identities passed them through (§6.1) |
| WP-CLI arguments (P3.1) | WP-CLI reads global parameters anywhere, even after `--` (`--require=`/`--exec=` ran code there). `WpCli::arg` refuses every global in every form except the §6.12 overrides, and a `--url=` override must be a valid site URL. Names match exactly, so `--req=` is not a global (§6.12) |
| Server CLI (P2.1) | Each field is declared once (`server/fields.rs`), after 17 of 27 audit mutants survived (e.g. `server defaults --connect-timeout 30` silently did nothing). New flags: `server defaults --jump/--known-hosts/--ssh-config`, `server add/edit --connect-timeout`, each with `--unset`. `server remove` re-checks the confirmed server, sites and groups under the lock (`inventory_changed`). New code `internal_error`. "Offline" reworded to "no SSH" (the background update check may still contact GitHub) (§4.5, §5.2) |
| Inventory library (P2.4) | `io::update_tracked_with` hands the change the fingerprint of the bytes loaded under the lock (Node no longer re-reads). `io::check_path` + a pre-lock target check: refused targets create no lock file or directory; file names ending in `.` or a space are refused (Windows strips them, so two spellings locked different lock files). A forced save refuses a newer inventory, readable or not, and a file it cannot read; damaged, older and same-version files are still replaced (§7) |
| Node (P2.4) | A rejecting `async` `update()` callback crashed Node even after the caller caught the refusal; the rejection is now handled through the `then` captured at addon load (a subclass overriding `catch` crashed the first fix) and any thenable refused. Paths are checked as given (`x/.` was accepted). Hints fixed: `InventoryLocked` names the `update()` callback only when it caused the wait; `InventoryChanged` no longer suggests `force` (it discards the other process's edit). Non-enumerable keys refused (§11) |
| Process | A P2.1 auditor ran commands against the real `~/.apvm` (a zsh glob error skipped its env setup) and left a test `inventory.json`. Agent prompts now prefix the env on every command |

### Revision 13 (P1.6 implementation and audit, 2026-10-12)

| Topic | Change |
|---|---|
| API | `io::Fingerprint` (SHA-256 of the exact bytes, or missing; opaque, `missing()`, `is_missing()`), `io::load_tracked`, `io::save_if_unchanged` and code `inventory_changed`, as revision 12 says. From the audit: `io::save` now returns the fingerprint of what it wrote, and `io::update_tracked` returns `TrackedUpdate { value, inventory, fingerprint }`. Reloading after a forced save or an `update` to get a fingerprint could pair the object's inventory with another process's later edit, and the next tracked save would then lose that edit (reproduced) |
| Refusals | `save_if_unchanged` compares the file once before taking the lock (a mismatch then is final: every writer replaces the file in one rename) and again under it, so a refused save usually creates no lock file and never re-creates a deleted directory. A file grown past 16 MiB is `inventory_changed`, not `inventory_invalid` |
| Read-only | A tracked save of a newer (read-only) inventory is refused with `inventory_read_only`, even when nothing changed; one replacing a newer file whole is refused too (checked under the lock, as in `update`) |
| Known limit | Deleting `inventory.json.lock` while a writer holds it lets the next writer in (it locks a new file), so two edits can race. apvm never deletes it; the crate README says not to. A post-lock inode check would not help: the second writer's lock file is genuine |

### Revision 12 (no lost edits from Node, 2026-10-12)

| Topic | Change |
|---|---|
| The problem | `SiteInventory` (NAPI) is load → edit in memory → `save()`. A plain save writes back the whole document, so an edit made by another process in between (a parallel test worker, `apvm site add` in a terminal while a long-running Node tool holds the inventory) disappears silently. The CLI is not affected: each command is one `io::update` |
| Library (new P1.6) | `io::load_tracked` returns the inventory with a `Fingerprint` of the exact bytes read (or "missing"). `io::save_if_unchanged` re-reads under the lock and writes only when the file still matches, else fails with the new code `inventory_changed` (nothing written); it returns the new fingerprint, so later saves chain. Byte-identical content is not a conflict; a file deleted or created since the load is |
| Node (P2.4) | `save()` refuses with `InventoryChanged` when the file changed since `load()`; the object keeps its unsaved changes, so the app reloads, reapplies and saves. `SiteInventory.update(fn)` runs load → `fn` → save in one locked step (the CLI's path), so it never conflicts. `save({ force: true })` overwrites on purpose (e.g. restoring a backup). §4.5, §7, §8.1, §11 |

### Revision 11 (decisions after P1, 2026-10-12)

| Topic | Change |
|---|---|
| Inventory lock | Writers wait at most 10 s (`io::LOCK_WAIT`) for a busy lock, polling `File::try_lock` (5 ms doubling to 100 ms), then fail with the new code `inventory_locked`; nothing is written. Before, a stuck holder blocked every writer forever (§4.5, §7) |
| `apvm info` | The `Family:` section added in P1.4 stays |
| Same WordPress | The revision 10 key stays (exact host, port, user, `proxy_jump`, `ssh_config_file`, path); P6.4's realpath key covers the rest |

### Revision 10 (adversarial audit of P1.2–P1.5, 2026-10-12)

| Topic | Change |
|---|---|
| Inventory writes | `update` refuses a newer (read-only) inventory even when the change replaces the document whole (it was rewritten as version 1). Documents over 16 MiB are refused on write as on read, so apvm never writes a file it would refuse to load. Paths that name no file (empty, `/`, `..`, a trailing `/` or `/.`) are refused by `load` and `save` alike (§7) |
| Same WordPress | Hosts are compared exactly, not case-folded: `ssh -G` (OpenSSH 10.x) matches `Host` patterns case-sensitively, so `Prod` and `prod` can reach different machines (verified). The key also holds `proxy_jump` and `ssh_config_file`: one internal address behind two bastions, or one alias in two ssh_config files, can be two machines (§4.2) |
| Zip readers | WordPress unzips with libzip (`ZipArchive::CHECKCONS`) and falls back to PclZip when libzip refuses a zip; PclZip uses the *first* end record, ignores Unicode path fields and treats DOS-folder-attribute files as folders. Verified with WordPress 7.1.3's code: a crafted zip inspected as `good` installed `evil/evil.php`. Inspection now refuses any zip the readers could read differently: one end record whose comment ends the file, a central directory that ends at it and holds exactly the declared records, consistent ZIP64 records, no renaming Unicode path field, no DOS folder attribute on files, no duplicate names (libzip refuses them; zip 8.6 merges them, which also bypassed the limits) (§6.10) |
| Zip limits | The entry count comes from the end record, before the zip crate parses entries (1 M entries took 663 MB before; now refused in 71 ms) (§6.10) |
| Headers | `Network: 0` falls back to `Site Wide Only`, as in WordPress (0 differences on 40 002 random headers against WordPress's own regexes under PHP); one-pass parsing (a 99 000-file zip took 12 s). Names stored as UTF-8 without the UTF-8 flag (macOS `zip`/`ditto`) are decoded as libzip does |
| Core hints | One helper feeds both `plugin_hints` and `project_for_slug`, so they cannot drift apart. Every value re-checked against all 43 cached artifacts (§3.1) |
| Later phases | Obligations noted in P2.1, P2.4, P8.1 (met), P8.5 and P10.1 |

### Revision 9 (P1.2–P1.5 implementation, 2026-10-12)

| Topic | Change |
|---|---|
| Inventory file | `io::{load, save, update, env_override}`. `load` takes no lock (a save is one rename). `update` writes only when the change succeeds and changes something. The lock file is created `0600` and never removed. Parents are created `0700`. Directory fsync is best effort: once renamed, the save has landed. Reads are capped at 16 MiB. Symlink refusal covers the file and its lock file (not the directories above: macOS's `/tmp` is a link); directories and special files are refused too (§7) |
| Settings | Every resolved value carries its source (`built-in`, `defaults`, `server`, `site`). SSH merges field by field: server, `defaults.ssh`, built-in (connect timeout 15 s, multiplex on, program `ssh`); a field none sets is left to ssh_config. Site settings: the site's value, else the built-in one. `command_timeout_secs` stays optional (operations own their defaults) (§4.2) |
| Targets | Union in inventory order, each site once; unknown ids reported first, with a hint when only case or spaces differ; a selection that matches no site is an error like an empty one; a selected group or server that adds no site is a warning (`NoSites`) (§4.2) |
| Core hints | `Apvm::plugin_hints` and `ProjectRegistry::plugin_hints` return `Result<PluginHints>`: a registered custom builder can declare invalid hints. `Error::Sites` and its napi mapping land here, not in P8.5. `Project::plugin_slugs` and `BackWPupBuilder::SLUG_FREE`/`SLUG_PRO` added; `apvm info` also shows a `Family:` section (§8.1) |
| Package | Two extra files, `package/archive.rs` (all zip I/O) and `package/layout.rs` (raw directory checks, revision 10). The file must be named `*.zip`. Only Stored and Deflated entries (what every WordPress unzip path handles). Every entry is decompressed and its size and CRC-32 checked, under a read budget (4× the file size + 1 MiB) that stops shared-data entries and fake end records (zip 8.6 retries each candidate). A top-level `.DS_Store` is refused, not ignored: WordPress's `dirlist` counts hidden files, so `install_package` would see two items. `enclosed_name()` alone accepts absolute paths in zip 8.6, so apvm applies its own path rules (§6.10) |
| Codes | New `inventory_io` (the inventory file, its lock or its directory cannot be read, written, locked or created, or is not a regular file) (§4.5) |

### Revision 8 (adversarial audit of P1.1, 2026-10-12)

| Topic | Change |
|---|---|
| Round trip | `run_as` users named `auto` or `login`, and an `owner` user named `auto`, are refused. They were saved as the keywords, so a reload changed who WP-CLI runs as |
| `wp_cli` | Restricted by shape, not just characters: one program (a command name or an absolute path), or a PHP interpreter (`php`, `php8.3`, `ea-php81`, …) with its `-n`/`-q` options and an absolute WP-CLI script; at most 4 tokens. Before, `["sudo", …]`, `["env", "-u", …]` or `["wp", "eval-file", …]` could wrap or replace WP-CLI (verified: a root `chown` through the §6.2 sudoers) |
| SSH local paths | `identity_file`, `known_hosts_file`, `ssh_config_file` and `binary` hold only `[A-Za-z0-9._/\:+-]`, `~` only as a leading `~/`, no leading `-`, and no empty, `.` or `..` component (so `~/../../dev/null` cannot pass for a file). Why: ssh expands `%` tokens and `${VAR}` in key and known_hosts paths, and splits known_hosts paths on whitespace. For a ProxyJump it also pastes the ssh program and the `-F` path unquoted into a command run by the user's shell (verified: `-F 'c$(touch x)'` ran `touch`). `known_hosts_file` may not be `none`, `NUL` or `/dev/…`, which would let any host key pass (T6) |
| `proxy_jump` | `none` (any case) is refused: it turns off a jump host set in ssh_config. At most 8 hops. A bracketed IPv6 address is allowed in the last hop only (ssh passes the others through `$SHELL -c`, where zsh fails with "no matches found"; verified), and it must parse as IPv6 |
| Users and root | Names made only of digits, and `.` / `..`, are refused (tools read `0` as root). `root` is matched in any letter case, and in the `owner` group too |
| Text | Every Unicode Cf, Zl and Zp character (zero-width, tag, line-separator and bidi characters) is refused, and escaped in messages, along with control characters. Remote paths refuse whitespace other than spaces, and components that start or end with a space. Messages quote values with `'` and `\` escaped, so a value cannot pass for message text |
| `url` | User info is refused without being echoed (the old message showed the password). IPv6 hosts must parse as IPv6. DNS labels are 1–63 characters, with no leading or trailing `-`. A host of digits and dots must be an IPv4 address. No `.` or `..` path segment |
| Parsing | `null` also reads as unset for `defaults`, `ssh` and the lists. `ownership` is read from a string only. `version` is read from a JSON object only, so a positional `[2]` is invalid, not "newer". An unsupported newer document keeps its problems (`Error::problems`). A generic walk finds records written as arrays |
| Hints | A project has variants on every slug or on none |
| Later phases | The audit's obligations are noted in P3.1, P3.3, P3.4, P4.2, P6.3, P6.4 and P8.1 (met) |

### Revision 7 (P1.1 implementation, 2026-10-11)

| Topic | Change |
|---|---|
| Hints | `PluginHints` hold every apvm project (≥ 1 slug), so `--project` also works for single-slug projects. Family traits (`conflicts_when_active`, `shared_data`) need ≥ 2 slugs. A slug with several variants needs a marker on each, and its markers must share one file and not overlap (one needle inside the other), so a missing marker file means an unknown layout, never another variant (§6.9) |
| Newer inventory | Read-only only when every field and value in it is known here. Otherwise it is refused with `inventory_unsupported`, never read with parts ignored: an ignored field could be a setting that restricts apvm (§7) |
| Strict parsing | Records written as JSON arrays are refused (serde reads them by position, which bypasses field names). `null` means unset. A leading UTF-8 BOM is ignored (§7) |
| Allowlists | Remote paths must be canonical (no empty, `.` or `..` component, no trailing `/`, not `/`), so one site cannot hide behind two spellings (same-WordPress warning, site lock). Control and bidirectional-formatting characters are refused in paths and free text, and escaped in messages. The first `wp_cli` token must not start with `-` (an `env` option). `root` as `run_as` or `owner` needs `allow_root`. `owner: auto:<group>` is refused. Timeouts, names and notes have ranges. `proxy_jump` IPv6 hosts need brackets (§7) |
| Codes | New `inventory_unsupported` and `inventory_read_only` (§4.5) |
| Modules | `allowlist` (value rules; split into `allowlist/{mod, net, paths}.rs` in revision 8) and `problem.rs` (located problems) join the crate (§8) |

### Revision 6 (CI on the branch, 2026-10-11)

| Topic | Change |
|---|---|
| CI | `ci.yml` temporarily runs on pushes to `feat/site-deployment` (P0); new last phase P12 removes the trigger after the merge |
| First CI run | Two fixes: `tests/e2e/sites/.shellcheckrc` (`source-path=SCRIPTDIR`, so the lint follows sourced files from any directory), and the git-isolation test now compares canonical paths (Windows prints `C:/…`, `canonicalize` yields `\\?\C:\…`). P0 is done |

### Revision 5 (adversarial audit of P0 and revision 4, 2026-10-11)

| Topic | Change |
|---|---|
| Root repair | The root `chown` rung is opt-in per site (`ownership: mirror-root`) and constrained: absolute path checked by root `stat`, `--from=<the foreign uid>` (never root, never the login user), no multi-linked files, `fs.protected_hardlinks = 1`. The default `mirror` never runs root and reports `ownership_unfixable` with the exact commands (§6.8) |
| Identity source | Never taken from what WordPress reports: U:G come from the login/root `stat` of `<path>/wp-content/plugins`. A different `WP_PLUGIN_DIR` blocks with `plugins_dir_mismatch` unless the site pins `plugins_dir` (§6.2) |
| Hermetic WP-CLI | Every call is `env WP_CLI_CONFIG_PATH=/dev/null <wp_cli> --skip-packages …`. The identity's WP-CLI config and packages never run; P0 showed both execute code on every call (§6.1) |
| umask | Set inside WP-CLI with `--exec='umask(umask() & ~0<g>);'` on every call, replacing the `sh -c` wrapper: no shell under sudo, and the identity's "other" bits are kept (§6.1) |
| `wp run` | Every WP-CLI global parameter except the allowed overrides is refused (`--exec`, `--require`, …). `search-replace` is read-only only with `--dry-run` and no `--export`/`--log`. Every `wp run` takes the site lock. Exit 255 means apvm could not run it (§6.12) |
| sudo | `-l` listing a rule is not enough (it may need a password), so the probe runs the exact command shape. Identity rules need `NOPASSWD: ALL`, and refused probes are logged by sudo (§6.2, §10) |
| Scripts | Every script starts with `LC_ALL=C`. `UploadScript` values use a strict allowlist, also applied to `remote_tmp_dir` (§6.1, §7) |
| Reads | Must-use plugins and drop-ins load under `--skip-plugins`, so a fatal there breaks reads. The boot check relies on the exit code only (§6.4, §6.14) |
| `DISALLOW_FILE_MODS` | Blocks file-changing operations (`file_mods_disallowed`) unless `--allow-file-mods` (§6.7) |
| BackWPup model | BackWPup has no activation hook: the loaded edition installs on `init` when the stored version differs. The plan notes and the fixtures follow that (§3.1, §6.9) |
| Evidence | §3.5 states only what checks assert, and names its single target, so the probe measures instead of assuming |

### Revision 4 (P0 results, 2026-10-09)

| Topic | Change |
|---|---|
| sudo refusals | `sudo -n` says "a password is required" for every refusal except requiretty, so the probe classifies with `sudo -n -l` (§6.2) |
| PHP fatals | Once WordPress has loaded, a fatal exits **1** ("There has been a critical error on this website."), not 255. The 255→254 remap stays, and the health check fails on any non-zero exit (§6.1, §6.4) |
| Upload quoting | `UploadScript` values also exclude `'`, and templates never contain `\\` or `\'` (fish) (§6.1) |
| umask | WordPress keeps setgid only when the identity's umask matches `FS_CHMOD_DIR`. File-creating steps now set a umask derived from the plugins dir (§6.1, §6.8) |
| Output noise | Parsers skip PHP notices before the JSON (WP-CLI 2.12.0 on PHP 8.5). The SSH classifier ignores the `accept-new` notice and locale warnings (§9, §3.5) |
| `DISALLOW_FILE_MODS` | WP-CLI ignores it, so the plan shows a warning (§6.7) |
| Harness | §12 and P0 describe the harness as built (`tests/e2e/sites/`). Phase tests reference its users and samples |

### Revision 3 (review feedback, 2026-10-09)

| Topic | Change |
|---|---|
| Free + pro independence | The `family_active` block is gone: free and pro install, activate, uninstall, reset and delete independently, and may coexist installed or active. The plan notes guard effects instead of blocking |
| Both active | `--keep-siblings` on `activate` and `install --activate` keeps an active sibling active; the default stays the verified switch |
| Status queries | New `apvm wp status` (`--expect`, `--version`, `--variant`, `--ownership`) plus `is-installed` / `is-active`; exit codes 0 / 1 / 3; NAPI `status`, `isInstalled`, `isActive` |
| Lock | New `apvm site unlock` for a stuck site lock |
| Command reference | §5 rewritten as a complete, organized reference |

### Revision 2 (review feedback, 2026-10-09)

| Topic | Change |
|---|---|
| Decisions §16 | Finalized: `apvm wp`, `--if-installed fail`, family rule blocks, owner identity, `inventory.json` |
| Variants | New §6.9: families, variant markers (pro-de vs pro-en verified), variant switch, `--variants`, `--project`, shared-data rule |
| Group | Identity is **owner + group** (`sudo -u U -g G`); group bits and setgid mirrored from the plugins dir; repair ladder `chgrp` (no root) → root `chown`; FTP-owned sites in the E2E harness |
| WP-CLI passthrough | New `apvm wp run` (§6.12) with a command classifier, refused-command list, confirmation for writes, NAPI `runWp` |
| Staging | Promoted to its own section (§6.6): location, upload, checksum, space check, cleanup, stale sweep |
| Script delivery | Scripts now travel over **stdin** (`sh -s`); only uploads use `sh -c` with allowlisted values |
| Concurrency | New per-site remote lock (§6.13) so two people never deploy to one site at once |
| New command | `apvm wp ownership [--fix]` (check/repair existing installs) |
| Library-first | §8.1 library contract; NAPI phases interleaved per capability; core uses `apvm-sites` now (hints + build→install) |

### Revision 1 (vs the first draft)

Arbitrary slugs and zips are in scope; inventory with defaults/servers/sites/groups; owner-aware execution; `--all` expanded by apvm; `reset`; one plan + one confirmation; `delete` deactivates first; key-only SSH (passwords → E1); local/docker transports → E2; hermetic and Docker E2E tests.

---

## 1. Goals and non-goals

| # | Goal |
|---|---|
| G1 | Persist servers, sites (a WP path per server), groups, one default SSH identity and per-server overrides. |
| G2 | Target one site, several sites, groups, all sites of a server, or every site. |
| G3 | Install an apvm plugin from a ref: cache hit → no build; miss → build (or release download) first. |
| G4 | Install any WordPress plugin zip, or several, on any target set. |
| G5 | List, activate, deactivate, uninstall, reset and delete, by slug, by apvm project, or `--all [--exclude]`. |
| G6 | Activation is its own command and an optional install step. |
| G7 | Removal is always two-phase. |
| G8 | Files end up with the plugins dir's **owner, group and group access**; `sudo` only in strict, documented shapes. |
| G9 | Variants are first-class: known slugs, detection on sites, free/pro fully independent (both installed or active allowed), switching by default with an opt-out, same-slug requests refused. |
| G10 | Run arbitrary WP-CLI commands on targets, with the same identity, safety and reporting. |
| G11 | Clear success/failure per site × plugin, `--json`, a diagnosable run log. |
| G12 | Library-first: every capability is an `apvm-sites` API; the CLI and NAPI are thin; core can use it. |
| G13 | Ask whether plugins are installed/active (and which version/variant), human-readable or as a script assertion. |

**Non-goals (3.4.0):** themes; managing WP-CLI itself (`wp cli update`, `wp package`); SSH passwords; FTP/SFTP-only hosts; Windows *remote* hosts (a Windows *client* works); hosts without POSIX `sh`; interactive `sudo` passwords.

---

## 2. Decisions

| # | Decision | Choice | Rationale | Rejected |
|---|---|---|---|---|
| D1 | Placement | New crate `apvm-sites`; its only apvm dependency is the leaf `apvm-process` (rev 15). `apvm-core` depends on it for plugin hints and build→install. | Zip installs and `wp run` need no GitHub/build stack; core stays the glue library (CLAUDE.md); one dependency direction | All in core; CLI-only |
| D2 | Transport | System OpenSSH, argv only (no local shell) | Inherits `~/.ssh/config`, agent, known_hosts; no new crypto deps | `russh`/`async-ssh2-tokio` |
| D3 | Script delivery | **stdin**: remote command `sh -s`, script on stdin. Uploads: `sh -c '<script>'` with allowlisted values only | sshd runs commands via the login shell (§3.4). With stdin delivery that shell parses only `sh -s`, so `wp run` arguments may contain any byte but NUL | Quoted command strings for everything (fish mangles `\\`; csh rejects newlines) |
| D4 | Identity | `run_as = auto`: run as the plugins dir's **owner U with primary group G** (`sudo -n -u U -g G`); root only by explicit opt-in | Files *and* activation side effects get owner + group right from creation | SSH user + chown afterwards (kept as `run_as = login`) |
| D5 | Ownership | `ownership = mirror`: verify owner, group and group bits after file-creating steps and owner/group before removals; repair without root; never a root `chown` (P6.3 audit; `mirror-root` is deprecated and acts as `mirror`) | Your FTP-user/`www-data` layout; a root `chown -R` is racy against the site's own code (§3.5), so a foreign owner is left to an administrator with the exact commands | Always chown; root chown by default; opt-in guarded root chown (rev 5 until the P6.3 audit) |
| D6 | Modes | Mirror only the **group** bits (r/w/x, setgid) the plugins dir grants; only add, never remove; never touch "other" (o+w reported) | Web server keeps group read/write; nothing is ever loosened beyond the dir's own policy | Copying full modes; leaving it to `FS_CHMOD_*` alone |
| D7 | Safety model | plan → confirm → apply → verify → report | One review per batch; dry-run = plan | Per-conflict prompts |
| D8 | Concurrency | Sites in parallel (`--jobs` 4, ≤ 4 per server); steps per site strictly sequential; a per-site remote lock | `active_plugins` is one option; WP empties `wp-content/upgrade/` on every extraction (§3.3); two operators | Parallel steps per site |
| D9 | Removal | Pass 1 deactivate (own process) and verify; pass 2 uninstall/delete | BackWPup guard (§3.1) | `--deactivate` / `--uninstall` shortcuts |
| D10 | Verbs | `uninstall` = data + files · `reset` = data (`--skip-delete`) · `delete` = files; all deactivate first | Three outcomes, three verbs | Flags |
| D11 | `--all` | apvm expands to explicit slugs (no must-use/dropin) | Per-plugin verification still applies | WP-CLI `--all` |
| D12 | Already installed | `--if-installed fail` (default) \| `skip` \| `replace` (`--force`) \| `reinstall` | No silent destruction | Prompting per site |
| D13 | Health | After activation, a full WP boot (`wp option get siteurl`) must succeed | Catches "activated but the site fatals" | — |
| D14 | Multisite | Reads from day one; mutations blocked until P10 | Never delete files a subsite uses | Shipping a hole |
| D15 | Inventory | `~/.apvm/inventory.json`, `APVM_INVENTORY`, `0600`, atomic, locked, versioned, unknown fields rejected | Editable, shareable (no secrets), test-isolatable | SQLite; `config.json` |
| D16 | Credentials | Identity *paths* + agent; no stored secrets | Nothing to leak | Plaintext passwords |
| D17 | Grammar | `apvm server\|site\|group <verb>`; `apvm wp <verb>` (incl. `run`, `ownership`) | Existing `<noun> <verb>` style; no clash with `apvm list/info` | `apvm plugin …` |
| D18 | Build source | `Apvm::build` into a private temp dir; plan with the declared slug; the zip's slug must match | No pipeline changes; a confirmed plan can't drift | Separate cache-only path |
| D19 | Variants | Builders declare slug per variant, markers, "conflicts when active together" and "shared data" → `PluginHints` → `apvm-sites` (no plugin-specific code). Free and pro stay independent: apvm refuses only two variants of one slug, switches by default when activating next to an active sibling (`--keep-siblings` keeps both), and annotates plans with the guards' effects | QA needs both installed or active; BackWPup's guards are the plugin's intended behavior, so apvm reports them instead of overriding them | Blocking removal while a sibling is active (revision 2); hard-coding BackWPup in `apvm-sites` |
| D20 | WP-CLI passthrough | `apvm wp run`: argv-only, identity-run, classified (read-only allowlist; else confirmation / `allowWrites`), refuses target-changing params and interactive/unsafe commands | Power without shell injection or silent writes | A shell passthrough; no passthrough |
| D21 | Site lock | `mkdir`-based lock in the remote tmp dir, holder info, 30 min TTL; `apvm site unlock` | Atomic on POSIX, no DB writes, no WP boot | `wp option add` lock (writes the site DB) |
| D22 | Status queries | `apvm wp status` (assertions via `--expect`/`--version`/`--variant`) + `is-installed`/`is-active`; exit 0 met · 1 not met · 3 undetermined | Scripts and CI can assert deployment state; an unreachable site never reads as "not active" | Using `list` for checks; exit 0/1 only |
| D23 | WordPress user | Lifecycle steps and `wp run` pass `--user=<ID>`: the site's `wp_user`, else the lowest-ID eligible administrator (super admin on multisite), resolved in every probe and never saved; `wp_user: false` = none; reads set no user (§6.16) | Plugin code that runs during activation sees a real admin, as in the dashboard; a fresh pick never goes stale; the inventory stays user-written | Running as user 0; saving the pick; refusing sites without `wp_user` |
| D24 | OPcache | Document it; after file changes, print one note (§6.4). Never reset a cache | WP-CLI cannot clear PHP-FPM's OPcache (separate process); clearing it means a web-reachable PHP file or a root `php-fpm` reload with a per-host service name, both against §10 | An HTTP reset endpoint; a root reload |

---

## 3. Verified ground truth

### 3.1 This repository and the BackWPup artifacts

Zip roots (`zipinfo -1`, real artifacts in `~/.apvm/cache`):

| Plugin | Variant | Slug (zip root) | Main file | Header `Plugin Name` |
|---|---|---|---|---|
| backwpup | `free` | `backwpup` | `backwpup.php` | `BackWPup` |
| backwpup | `pro-de` | `backwpup-pro` | `backwpup.php` | `BackWPup Pro` |
| backwpup | `pro-en` | `backwpup-pro` | `backwpup.php` | `BackWPup Pro` |
| wp-rocket | — | `wp-rocket` | `wp-rocket.php` | `WP Rocket` |
| imagify | — | `imagify` | `imagify.php` | `Imagify` |

- **pro-de vs pro-en:** a full-tree diff of both builds at commit `1dceea8` (9.99.99) differs only in `inc/Pro/License/License.php`, `WC_API_URL = 'https://backwpup.de/'` vs `'https://backwpup.com/'` (plus a POT timestamp). Headers are identical, so the variant can only be told apart by that file. The build uses `gulp pro --language=de|en`.
- **Both variants are network-only:** `Network: true` in free and pro.
- **Shared main-file guard:** line 25 of both main files is `if ( defined( 'BACKWPUP_PLUGIN_LOADED' ) || class_exists( \BackWPup::class, false ) ) { return; }`. With two variants active, only the first one loaded runs; the other returns before registering anything, including its `register_deactivation_hook` (line 96 in 5.7.6).
- **No activation hook; install on `init`:** BackWPup 5.7 registers no activation hook.
  - On every request in which it is the loaded edition, `src/Plugin/Plugin.php` schedules `BackWPup_Install::activate` on `init` when the `backwpup_version` site option differs from its own version (or its cleanup cron is missing).
  - So the install runs on the first request after activation, never in WP-CLI's activation request.
  - With both editions active, only the one loaded first (pro, §3.5) ever runs it, and only after a version change.
- **Shared uninstall guard and data:** both `uninstall.php` files clean up only `if ( ! class_exists( \BackWPup::class ) )`, and they drop the same tables/options. Uninstalling a variant while a sibling is **active** removes its files but keeps the shared data (BackWPup's intended behavior); with no sibling active, it wipes data the sibling also uses.
- **Other facts:** `default_variants` = `free` + `pro-en` (two different slugs). Sizes run from 2.9 MB (Imagify) to 11 MB (BackWPup Pro). `apvm build` uses `-v` for `--ver`.

### 3.2 WP-CLI (latest stable 2.12.0, published 2025-05-07)

| Fact | Source |
|---|---|
| `plugin uninstall [--deactivate] [--skip-delete] [--all] [--exclude]`; an active plugin gets `The '<x>' plugin is active.` and is skipped; `--skip-delete` runs only the uninstall procedure | handbook + `Plugin_Command` |
| `plugin deactivate [--uninstall] [--all] [--exclude] [--network]`; a network-active plugin without `--network` is refused with a warning | handbook + source |
| `plugin delete` removes files, with no active check | handbook + source |
| `plugin install <plugin\|zip\|url>… [--force] [--activate] [--activate-network]`; `--force` → `DestructivePluginUpgrader` | source |
| `--slug`, `--with-dependencies` arrived in extension-command 2.3.0 (2026-03-09), after 2.12.0, so they are not used | releases |
| `plugin list`: fields include `name,status,version,file,title`; statuses `active, active-network, dropin, inactive, must-use`; `--skip-update-check` | source docblock |
| Batch results: any failure → `WP_CLI::error("Only … X of Y")` / `"No plugins …"` | `utils.php` |
| WP-CLI forces the filesystem method `direct`, so files are created as the OS user/group running `wp` | `Runner.php` |

### 3.3 WordPress core

| Fact | Consequence |
|---|---|
| `unpack_package`: extracts into `wp-content/upgrade/<zip basename>` and **empties `upgrade/` first** | One install per site at a time (D8, §6.13) |
| `install_package`: a single top-level folder becomes the plugin dir; otherwise the zip basename is used | Require one root; fixed upload names are harmless |
| Non-empty destination without `clear_destination` → `folder_exists` | `--if-installed` |
| Extraction: dirs `FS_CHMOD_DIR = fileperms(ABSPATH) & 0777 \| 0755`, files `FS_CHMOD_FILE = fileperms(ABSPATH.'index.php') & 0777 \| 0644`; zip symlinks become regular files | Modes follow ABSPATH, not the plugins dir. On FTP-style sites the group bits may need mirroring (D6) |
| `validate_plugin_requirements`: WP/PHP requirements, then `plugin_missing_dependencies` (WP ≥ 6.5) | Activation order = dependency order |
| `uninstall_plugin`: defines `WP_UNINSTALL_PLUGIN` and includes `uninstall.php`, or `include_once`s the main file for `register_uninstall_hook` | D9 |
| `deactivate_plugins` does not check dependents | — |

### 3.4 OpenSSH, sudo, coreutils

| Fact | Source |
|---|---|
| `ssh` exits with the remote status, or 255 on error | ssh(1) |
| "All commands are run under the user's login shell" | sshd(8) |
| First ssh_config value wins; `-o` beats config files; `ControlMaster`/`ControlPath` (`%C`)/`ControlPersist`; `accept-new`; `BatchMode`; `ServerAlive*`; `IdentitiesOnly` | ssh_config(5) |
| `MaxSessions` default 10 per connection | sshd_config(5) |
| Win32-OpenSSH lacks ControlMaster (community reports) | → no multiplexing on Windows |
| `sudo -n` never prompts; `--` ends options | sudo(8) |
| `sudo -g G`: primary group G; "The sudoers policy permits any of the target user's groups to be specified via the -g option"; a user-only Runas_Spec allows "any group the target user belongs to" | sudo(8), sudoers(5) |
| `env_reset` sets `HOME`, `SHELL`, `USER`… for the target user | sudoers(5) |
| GNU `chown`: `-P` is the recursive default; `-h` acts on links; apvm passes `-R -P -h` | coreutils |
| Local: OpenSSH_10.3p1, Docker 29.8.2, Compose v5.5.1, rustc 1.99.0 | `--version` |

### 3.5 Verified in P0 (harness; 2026-10-09, re-run after the audit 2026-10-11)

**How:** `tests/e2e/sites/verify.sh` checks every row below over real SSH (check ids in brackets). It asserts each fact; INFO checks only record versions and network-dependent behavior. CI runs it in the `e2e-sites` job.

**Where it ran:**
- Clients: macOS (OpenSSH 10.3p1), an Ubuntu 24.04 container (OpenSSH 9.6p1), and CI's GitHub-hosted `ubuntu-24.04` runner (job `e2e-sites`, run 38189801662, 2026-10-11: 43 pass, 0 fail, 2 INFO, 1 SKIP; the optional real-BackWPup check is skipped there).
- Target: Debian 13, OpenSSH 10.0p2, sudo 1.9.16p2, WordPress 7.1.3, PHP 8.4.26, WP-CLI 2.12.0.
- Also run once on a PHP 8.5.11 build of the same target.

**Result:** 43 asserted checks pass, 2 INFO, 0 fail. The optional real-BackWPup check passes too (locally).

**Scope:** one target. Other distributions (RHEL), sudo-rs, other WP-CLI and sudo versions are unverified, which is why the probe (§6.2) measures what it relies on instead of assuming it. ⚠ marks a deviation from what the plan first assumed; its fix is in revisions 4 and 5.

**WP-CLI 2.12.0**

| Item | Result | Plan impact |
|---|---|---|
| `--skip-delete`, `plugin list --skip-update-check` | Both present. `uninstall --skip-delete` runs `uninstall.php`, keeps the files, and leaves the plugin `inactive` [wpcli.uninstall-skip-delete] | — |
| `install --force` over an active plugin | It stays active at the new version, and the activation hook does not run [wpcli.force-over-active] | — |
| `WP_CLI::error` exit status | 1 [wpcli.exit-codes] | — |
| ⚠ PHP fatal exit status | **255** only before WordPress loads (`--skip-wordpress`), or during activation, where WordPress turns its fatal handler off while it sandboxes the plugin. `fatal-activate` exits 255 and stays inactive. **Once WordPress has loaded**, its default fatal-error handler prints `Error: There has been a critical error on this website.` and exits **1** [wpcli.exit-codes, wpcli.activation-failures] | §6.1, §6.4 |
| Network-only plugin without `--network` (multisite) | WP-CLI network-activates it anyway: exit 0, `Plugin 'x' network activated.` Deactivating a network-active plugin without `--network` is refused with exit 1: `Warning: Plugin 'x' is network active and must be deactivated with --network flag.` / `Error: No plugins deactivated.` [wpcli.network-only] | — (flags are derived) |
| `--skip-plugins=<slug>` and the deactivation hook | The hook is skipped. A plugin that breaks every request can be deactivated this way, repeatedly, and reads with `--skip-plugins --skip-themes` keep working [wpcli.skip-plugins-hook, wpcli.activation-failures] | — |
| ⚠ Must-use plugins and drop-ins | They still load under `--skip-plugins` (an `object-cache.php` drop-in included), and a fatal must-use plugin makes `plugin list` exit 1 with the critical-error message [wpcli.mu-plugins-load] | §6.14, §10 |
| ⚠ User config and packages | A `require:` in the identity's `~/.wp-cli/config.yml` and an installed package both run code on every call, `--skip-plugins` or not. `--skip-packages` stops only the package. `env WP_CLI_CONFIG_PATH=/dev/null` plus `--skip-packages` stops both, and output stays clean [wpcli.config-isolation] | §6.1 |
| `WP_CLI_VERSION` in `wp eval` | `2.12.0` [wpcli.version] | — |
| ⚠ `DISALLOW_FILE_MODS` | WP-CLI ignores it: install, activate and delete all succeed [wpcli.disallow-file-mods] | §6.7 blocks |
| Messages | Partial batch: `Warning: The 'x' plugin could not be found.` / `Error: Only activated 1 of 2 plugins.` Nothing activated: `… / Error: No plugins activated.` Uninstalling an active plugin: `Warning: The 'x' plugin is active.` / `Error: No plugins uninstalled.` All exit 1 [wpcli.exit-codes, wpcli.uninstall-active] | — |
| `Requires Plugins` | Activating the child first fails with exit 1 (`… requires 1 plugin to be installed and activated: …`). Deactivating the parent under an active child is allowed (exit 0; the child stays active) [wpcli.requires-plugins] | — |
| `plugin list` rows | Must-use: name = file name without `.php`. Drop-in: name = file name **with** `.php` (`advanced-cache.php`), version empty. Single-file plugin: `hello` → `hello.php` [wpcli.list-read] | Parser fixtures (P4.1) |
| ⚠ PHP 8.5 | Every WP-CLI 2.12.0 run raises `E_DEPRECATED` ("Case statements followed by a semicolon…", from react/promise). The image's default php.ini hides it. With `display_errors` on, it lands on stdout before the JSON, and the payload stays the last line. On PHP 8.4 nothing precedes it [wpcli.php-notices, run on both builds] | §9; the harness pins PHP 8.4 |
| `search-replace --dry-run` | With `--log=<file>` it still writes the log file; `--export` is refused with it (`Error: You cannot supply --dry-run and --export at the same time.`, exit 1); the database is untouched [wpcli.search-replace-dry-run] | §6.12 |

**sudo**

| Item | Result | Plan impact |
|---|---|---|
| ⚠ `sudo -n` messages | `sudo: a password is required` for **every** refusal: password needed, user not in sudoers, runas user or group not allowed, command not allowed. sudo authenticates before it applies the policy. Only requiretty differs: `sudo: sorry, you must have a tty to run sudo`. Always exit 1 [sudo.messages] | §6.2 |
| `sudo -n -l [-u U -g G] CMD` | Allowed: prints the command path, exit 0. The user has password-less rules but not this one: exit 1 with **no output**. The user has no password-less rule: "a password is required" [sudo.classification] | §6.2 |
| ⚠ `-l` vs a password rule | `sudo -n -l -u www-data true` prints `/usr/bin/true` (exit 0) for a rule that needs a password, because the user also has a NOPASSWD rule (`listpw=any`). The real command is still refused [sudo.classification, user `mixed`] | §6.2 |
| `sudo -n -u ftpuser -g www-data` | Works with the plain `(ftpuser)` Runas form, because `ftpuser` ∈ `www-data`, and with the explicit `(ftpuser : www-data)` form. `-g root` is refused [sudo.owner-and-group, sudo.classification] | — |
| `runuser -u U -g G --` (root login) | Works [sudo.runuser] | — |
| Environment | HOME is the target's (`/var/www` for www-data). `LC_ALL` set before sudo reaches the command. umask is `0002` for SSH logins and sudo (Debian `pam_umask`, user-private groups) but **`0022` under `runuser`** [sudo.env-and-umask] | §6.1 |
| Audit trail | Each refused `sudo -n` probe adds a sudo log entry [sudo.audit-trail] | §6.2, §10 |
| sudo-rs (P4.2 audit, 0.2.13 on Ubuntu 26.04; not in the harness) | Under `-n`: `sudo: interactive authentication is required` for a rule that needs a password (and the listing of a user whose rules all do); `sudo: I'm sorry <user>. I'm afraid I can't do that` for a command no rule allows, also for a user without rules; `-l` of a user without rules: `sudo: Sorry, user <user> may not run sudo on <host>.`; listing a rule that needs a password: the command path, exit 0; no `requiretty` setting. Ubuntu 25.10 prints `sudo-rs:` instead of `sudo:` | §6.2: phrases matched without the prefix; a user without rules is `sudo_not_allowed` there |

**Groups and permissions** (on `ftpsite`: `ftpuser:www-data`, dirs 2775)

| Item | Result | Plan impact |
|---|---|---|
| ⚠ WP-created dirs vs setgid | WordPress `mkdir()`s, then chmods to `FS_CHMOD_DIR` only when `fileperms & 0777` differs, and PHP's `chmod()` clears setgid. With umask `0002`, new dirs are 2775 (setgid and group kept). With `0022`, they end up 0775 (setgid lost) [perms.install-matrix] | §6.1, §6.8 |
| ⚠ `ftpuser`'s own install (primary group `ftpuser`) | With umask `0002`: no mismatch, thanks to setgid inheritance. With `0022`: every entry `ftpuser:ftpuser`, no setgid. Rungs 1 (`chgrp -R -h`) and 3 (`chmod g+rwxs` / `g+rw`) repair it as `ftpuser`, without root [perms.install-matrix, perms.repair-without-root] | Ladder confirmed |
| umask relaxation with `--exec` | `--exec='umask(umask() & ~0070);'` turns an identity umask of 0022 into 0002, 0027 into 0007 and 0077 into 0007 inside WP-CLI ("other" bits kept); an install under a 0022 identity then needs no repair [perms.umask-exec, perms.install-matrix] | §6.1 |
| Activation side effects | Files written into `wp-content/` get `ftpuser:www-data` [perms.side-effects] | — |

**Shells and SSH**

| Item | Result | Plan impact |
|---|---|---|
| `sh -s` with `</dev/null` | Same on dash, bash and busybox ash, including the 255→254 remap. Without `</dev/null`, under bash a command eats the rest of the script (bash reads piped stdin unbuffered); dash and ash had already buffered it [shells.stdin-delivery] | Rule confirmed |
| `.bashrc` noise | Debian bash sources `~/.bashrc` for SSH commands. The noise lands on stdout before the nonce and on stderr; framing isolates the payload in both delivery modes [shells.bashrc-noise] | — |
| ⚠ `sh -c '…'` quoting under bash, dash, zsh, fish and tcsh login shells | Every printable ASCII character but `'` and `\` (`!`, `$` and backtick included), tab and UTF-8 survive all five. **fish** fails on a `'` inside a value ("quotes are not balanced") and turns `\\` into `\`; the other four keep both [shells.sh-c-quoting] | §6.1 |
| Upload: `sh -c` + `sudo tee` + SHA-256 | Works through every login shell (4 MiB) [shells.upload-mode] | — |
| `ssh [opts] -l USER -- HOST 'sh -s'` | Accepted [shells.ssh-argv] | — |

**Harness basics**

| Item | Result | Plan impact |
|---|---|---|
| Official image ownership | `/usr/src/wordpress` is `www-data:www-data` (755/644) [harness.image-ownership] | — |
| WP-CLI as `www-data` | HOME is `/var/www`, owned by root. Reads and zip installs print no warnings. Only cache-using commands warn (`Warning: Failed to create directory '/var/www/.wp-cli/cache/'`) [harness.wp-as-www-data] | — |
| `mktemp -d /tmp/apvm.XXXXXXXXXX` | Gives `/tmp/apvm.` + 10 × `[A-Za-z0-9]`, owned by the identity's owner:group, mode 0700 [harness.mktemp] | — |
| Root repair primitives | On a quiet tree, `chown -R -P -h --from=<uid>` changes only entries owned by that uid (a root-owned file inside stays root's) and changes links themselves, never their targets; root `stat -c %F` tells a real slug (`directory`) from a symlinked one; `find ! -type d -links +1` lists hardlinked files; `fs.protected_hardlinks` is 1 on the kernels tested [harness.root-repair-guards]. **Not atomic (P6.3 audit, coreutils 9.7, strace):** `chown -R` compares `--from` against a name-based `fstatat`, then `fchownat`s by name, post-order, the top entry by absolute path; an account that can rename in a parent (the site's PHP in a group-writable `plugins/`) swaps paths between the two and redirects root outside the plugin, and `protected_hardlinks` still lets it hardlink another uid's `g+rw` file in. No check before the call closes that window, so apvm never runs it (§6.8) | §6.8 |
| Plugins dir the login user cannot reach | `stat` fails with `Permission denied`. Root `stat` works (sudoers `/usr/bin/stat`) [harness.stat-fallback] | — |

**BackWPup coexistence**

Checked on the fixtures (which model BackWPup 5.7's install-on-`init`, §3.1) and on real BackWPup **5.7.6** (free + pro-en, from the local apvm cache).

| Item | Result | Plan impact |
|---|---|---|
| Both active | The site boots, and the edition WordPress loads first runs. That is **pro**: `active_plugins` is sorted, and `backwpup-pro/` < `backwpup/` [family.both-active, family.real-backwpup] | Plan notes (§6.9) |
| ⚠ Install routine | Only the loaded edition installs, on the first request after activation, and only when the stored version differs. Pro activated next to free of the same version never installs; at another version it does; free activated next to pro never does [family.install-routine] | §3.1, §6.9 |
| Uninstall one while the other is active | The shared data is kept: real BackWPup keeps all its `backwpup*` options, and free's later uninstall removes every one of them [family.uninstall-shared-data, family.real-backwpup] | — |
| `uninstall --deactivate` (one process) | Exit 0 and the plugin is gone, but the guarded cleanup is skipped (`uninstall-kept`). Deactivate + uninstall as separate processes runs it (`uninstall-cleaned`) [family.one-process-removal] | D9 confirmed |
| Variant markers | `grep -F` of each marker, as the identity, tells pro-de from pro-en [family.variant-markers] | — |

**OpenSSH stderr samples** [ssh.*]

Exit 255 unless noted. P3.3 matches on these phrases, never on whole lines, because wording differs between versions, and only when ssh exits 255.

| Class (§4.5) | macOS, OpenSSH 10.3p1 | Ubuntu, OpenSSH 9.6p1 |
|---|---|---|
| `ssh_auth_failed` | `deploy@127.0.0.1: Permission denied (publickey).` (an unknown user gets the same) | Same |
| `ssh_host_key_unknown` | `No ED25519 host key is known for [127.0.0.1]:2722 and you have requested strict checking.` / `Host key verification failed.` | Same |
| `ssh_host_key_changed` | A `@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@` banner … `Host key verification failed.` | Same, plus `remove with: ssh-keygen -f … -R …` |
| `ssh_unreachable` (refused) | `ssh: connect to host 127.0.0.1 port 1: Connection refused` | Same |
| `ssh_unreachable` (DNS) | `ssh: Could not resolve hostname X: nodename nor servname provided, or not known` | `…: Name or service not known` |
| `ssh_timeout` (connect; recorded, network-dependent) | `ssh: connect to host 192.0.2.1 port 22: Operation timed out` | `…: Connection timed out` |
| `ssh_timeout` (banner) | `Connection timed out during banner exchange` / `Connection to 127.0.0.1 port N timed out` | Same |
| Remote exit 255 | Exit 255, stderr empty: indistinguishable from an SSH failure without the remap | Same |
| Noise (exit 0) | `Warning: Permanently added '[127.0.0.1]:2722' (ED25519) to the list of known hosts.`. A client forwarding an unknown locale (`SendEnv`) gets `bash: warning: setlocale: LC_ALL: cannot change locale (…)` | Same |


**Verified in P3.3** (2026-10-13; clients OpenSSH 10.3p1 on macOS, 9.6p1 on Ubuntu 24.04 and 10.0p2 on Debian 13, the last two in containers on the harness network; the audit added 7.6p1 on Ubuntu 18.04 and 8.2p1 on Ubuntu 20.04, the second audit 8.7p1 (Fedora 35), 8.9p1 (Ubuntu 22.04), 9.2p1 (Debian 12) and 10.6p1 (Alpine edge), also in containers there, and the third audit re-ran 7.6p1, 8.2p1, 9.2p1, 9.6p1 and 10.0p2 there (the whole Rust E2E suite on 10.0p2, as a non-root user), the fourth 7.6p1, 8.2p1, 9.2p1 and 9.6p1, and 10.5p1 on openSUSE Tumbleweed (the whole Rust E2E suite, as a non-root user), the fifth 7.6p1, 8.2p1, 9.6p1, 10.0p2 (glibc and musl) and 10.3p1 against a lab sshd and fake servers on the harness network, and `ssh -G` on ten platforms, the sixth 7.6p1, 8.2p1, 8.9p1, 9.2p1, 9.6p1, 10.0p2 (glibc and musl) and 10.6p1 the same way, and 10.3p1; OpenSSH sources at each release tag for what a version accepts) [ssh.jump-host-options, ssh.jump-host-shell-startup, ssh.jump-host-isolation, ssh.known-hosts-persistence, ssh.generated-config-rules, ssh.agent-isolation, ssh.system-config-include; `crates/sites/tests/ssh_e2e.rs`]

| Item | Result | Plan impact |
|---|---|---|
| What a jump host gets | `exec ssh -l <user> [-p <port>] -F <file> [-v] -W '[%h]:%p' <hop>` (from `ssh -v`); no `-o`, `-i` or other option of the main connection | P3.3: every option in a generated `-F` file |
| `-o` options and a hop | With `BatchMode`, `StrictHostKeyChecking`, `UserKnownHostsFile` and `-i` on the command line only, the hop used `~/.ssh/known_hosts` and `~/.ssh/id_ed25519`, and on a terminal asked `Are you sure you want to continue connecting`; with `accept-new` it still refused the unknown key | — |
| A generated `-F` and a hop | The hop read only that file: `No ED25519 host key is known for <hop> and you have requested strict checking.` with a usable `~/.ssh/known_hosts`, no prompt on a terminal, and `accept-new` recorded the hop's and the destination's key in the file's known_hosts; `~/.ssh/known_hosts` stayed untouched. A relative `-F` reaches the hop, which runs in ssh's directory | — |
| Precedence | Options at the top of a `-F` file beat an included `Host *` and `Match all` (first value wins); `-l`/`-p`/`-J` on the command line beat ssh_config; `-F` skips the system `ssh_config` | Include it |
| `Include` | A missing file is skipped silently; a relative path is read from `~/.ssh`; an included file writable by group or others is refused (`Bad owner or permissions`), while `ssh -F` reads the same file | Check `ssh_config_file` first |
| `~` and `HOME` | ssh expands `~` (and its default files) from the password database: `HOME=/x ssh -G` still names the real home | apvm writes absolute paths |
| Quoting | Double-quoted paths keep spaces, `#`, `'` and `=` (7.6p1–10.3p1); `%%` is a literal `%` in `IdentityFile` (7.6p1–10.3p1) and in `UserKnownHostsFile` from 8.4 only (7.6p1 and 8.2p1 look for a file named `…%%…`; a bare `%1` fails on 9.6p1+: `unknown key %1`); `${VAR}` is expanded in `IdentityFile` | §7 rules, P3.3 rendering (audit: `%` refused in known_hosts paths) |
| `-F none -G` | Prints the compiled-in defaults: `globalknownhostsfile /etc/ssh/ssh_known_hosts /etc/ssh/ssh_known_hosts2` on all nine; `sessiontype`, `stdinnull`, `forkafterauthentication` and `channeltimeout` lines only where the client has the option: none on 7.6p1 and 8.2p1 (a file setting `SessionType` fails there: `Bad configuration option: sessiontype`), the first three from 8.7p1 (8.7p1, 8.9p1, 9.2p1), all four from 9.6p1 (9.6p1, 10.0p2, 10.3p1, 10.6p1). `ChannelTimeout` is a 9.6 client option (9.2 added sshd's; 9.2p1's client refuses it). With those pins and an included `Host *` setting the opposite, `-G` shows apvm's values on each (audit 2) | Finds the system `ssh_config`; tells which options apvm can pin |
| An ssh_config's session options (audit, 10.3p1) | `SessionType none`: no command, ssh waits until killed. `StdinNull yes`: exit 0 and the script never arrives. `ForkAfterAuthentication yes`: exit 0 at once, the command runs on in a detached ssh. `ChannelTimeout session=2s`: a command silent for about 2 s is cut, exit 255 with an empty stderr (so after the nonce line, `ssh_connection_lost`). Top-level `SessionType default`, `StdinNull no`, `ForkAfterAuthentication no`, `ChannelTimeout none` win, also through a jump host (whose `-W` keeps its own session type); `ControlPersist yes` with apvm's `ControlMaster no` changes nothing | Pinned when known |
| The generated file's directory (audit) | ssh, and a hop's `exec ssh …` (when ssh was started by a bare name), look programs up through `PATH` from it: with `PATH=:/usr/bin:/bin`, an `ssh` placed in that directory ran instead of `/usr/bin/ssh`, from apvm's own spawn | A private `0700` directory per call |
| `IdentityFile`, `IdentitiesOnly` | `IdentityFile` adds up across files: `ssh -G` lists apvm's key first, then an ssh_config's; `BatchMode yes` never runs `SSH_ASKPASS`, even with `SSH_ASKPASS_REQUIRE=force` (a passphrase key just fails) | Docs say "first", not "only" |
| OpenSSH 7.6p1 and 8.2p1 | The generated file works unchanged without the 8.7+ options: quoting, `RemoteCommand none`, `Tunnel no`; a hop gets `exec ssh -l deploy -F apvm-ssh-a.conf -v -W '[localhost]:22' <hop>` and refuses an unknown hop key with the strict-checking message, so it read the file. Hop failures end with `ssh_exchange_identification: Connection closed by remote host` (7.6p1) or `kex_exchange_identification: Connection closed by remote host` (8.2p1) instead of `Connection closed by UNKNOWN port 65535`. Not an SSH server: `ssh_exchange_identification: read: Connection reset by peer` (7.6p1), `kex_exchange_identification: banner line contains invalid characters` / `…: Connection closed by remote host` (8.2p1) | The plan's 7.6 minimum holds; classifier phrases |
| `accept-new` without persistence | known_hosts → `/dev/null`: `Warning: Permanently added …`, the command runs, nothing is kept. A file in a missing directory: `Failed to add the host to the list of known hosts (…)`, the command runs | Refused before ssh runs |
| More stderr samples (exit 255) | `Received disconnect from <ip> port 22:2: Too many authentication failures` (7 keys offered); `ssh: connect to host 2001:db8::1 port 22: Network is unreachable`; something that is no SSH server: `Connection closed by 127.0.0.1 port 8722`; behind a hop: `channel 0: open failed: connect failed: Connection refused` / `…: Name or service not known`, then `stdio forwarding failed`; every hop failure ends with `Connection closed by UNKNOWN port 65535`; a lost session: `Timeout, server target not responding.` (ServerAlive), `Connection to target closed by remote host.`. ssh ends its own lines with CR LF | Classifier table |
| Session pins at run time (audit 2) | The Rust E2E suite passes with every client above; its hostile ssh_config test runs from 8.7p1 (the three 8.7 options; ChannelTimeout too from 9.6p1) and skips before. Control on 8.7p1 without the pins: `StdinNull yes` → exit 0, the script never arrived; `SessionType none` → hangs | — |
| `AddKeysToAgent` (audit 2) | An ssh_config's `AddKeysToAgent yes` added the inventory's key to a running agent (10.3p1, `ssh-add -l`); a top-level `AddKeysToAgent no` before it kept the agent empty. `ask`/`confirm` call `ask_permission`, which uses ssh-askpass whatever `BatchMode` says (source, 7.6–10.6). Accepted from 7.2, first value wins (`-G` on 8.2p1–10.6p1; 7.6p1 does not print it) | Pinned |
| Shell startup and a relative `-F` (audit 2) | ssh runs a hop's `exec ssh … -F <value>` through `$SHELL -c`, which reads its startup file first (bash's `BASH_ENV`; zsh's `.zshenv` and fish's `config.fish`, read by every shell): one that runs `cd /` made `-F apvm-ssh.conf` fail (`Can't open user config file apvm-ssh.conf`), an absolute `-F` worked (macOS 10.3p1, zsh and bash) | Absolute path when shell-literal |
| ssh-askpass from a ProxyCommand (audit 2) | A user's `ProxyCommand ssh …` (no `BatchMode`) asked to confirm an unknown hop key through `SSH_ASKPASS` when it had no terminal and `DISPLAY` was set; with `SSH_ASKPASS_REQUIRE=never` inherited it did not (10.0p2). With a terminal it asks there: ssh shares apvm's session, and `apvm-process` keeps it so Ctrl+C reaches the tree | `SSH_ASKPASS_REQUIRE=never`; the terminal case is a known limit |
| Post-quantum warning (audit 2) | 10.1+ prints `** WARNING: connection is not using a post-quantum key exchange algorithm.` and two more `**` lines (CR LF) on every connection to a server without a PQ kex (10.3p1 → an 8.2p1 sshd), unless `KexAlgorithms` is set; exit 0 otherwise unchanged | Noise |
| A remote shell killed by a signal (audit 2) | `kill -9 $$` in the remote command: ssh exits 255 with an empty stderr (only the PQ warning, if any), like a lost connection; a killed child of the shell is the shell's status (137) | After the nonce: `ssh_connection_lost` (P6.2 re-reads) |
| `Include` state (audit 2) | A `Host`/`Match` block left open at the end of the included user config does not apply to the next `Include` (the system file's options still applied; 7.6p1, 8.2p1, 10.0p2, 10.3p1); a relative `Include` in an included file is read from `~/.ssh` | — |
| Older clients' notices (audit 2) | Before 8.5, `CheckHostIP yes` (default) makes `accept-new` print `Permanently added 'target,172.19.0.3' (ECDSA)` and record `target,172.19.0.3`; strict refusals name the client's preferred key type (ECDSA on 7.6p1 and 8.2p1, ED25519 from 8.5) | `host_key_notices` keeps ssh's naming |
| `~/.ssh` missing with `accept-new` (audit 2) | From 8.4 ssh creates `~/.ssh` (of the password database's home only) before adding a key; before, and for any other directory, it fails to add the key and runs the command (source) | Refused, with the directory and the fix named |
| Key file permissions (audit 2) | A key file others can read is ignored (`WARNING: UNPROTECTED PRIVATE KEY FILE!`) and the call fails as `Permission denied (publickey…)` → `ssh_auth_failed`; an agent holding the same key still logs in, so apvm does not refuse such a file | Audit 3: the classifier keeps the `Permissions 0644 for '…' are too open.` line (same text on 7.6p1, 8.2p1 and 10.3p1) |
| The system ssh_config, included (audit 3) | Plain ssh reads the system file without the owner/mode check it applies to `~/.ssh/config` and to every `Include`d file: owned by another user, or root's `0664`, ssh alone reads it, an `Include` of it fails with `Bad owner or permissions on /etc/ssh/ssh_config`; a default file this user cannot read (system `0600`, user `000`) is skipped by ssh alone and fails an `Include` (`Can't open user config file …: Permission denied`). Another owner and an unreadable system file on 7.6p1, 8.2p1 and 10.0p2; the rest on 10.0p2 [ssh.system-config-include] | apvm leaves unreadable default files out, and refuses a system file ssh would refuse to include |
| Older clients and `CheckHostIP` (audit 3) | 7.6p1 and 8.2p1, strict checking, host key known by name only: `Warning: Permanently added the ECDSA host key for IP address '172.19.0.3' to the list of known hosts.`, and the address is written to the known_hosts file (no new trust: the key was known) | Noise; not a `host_key_notices` entry |
| Dropping the terminal (audit 3) | A child that drops its controlling terminal with `TIOCNOTTY` (not a session leader) and its children cannot open `/dev/tty` (`ENXIO`) on Linux and macOS; Ctrl+C on the terminal still reaches it on Linux (the whole foreground process group gets `SIGINT`), not on macOS (BSD signals only the group's processes that still have the terminal) (Python on a pty, Darwin 25, Debian 13) | ProxyCommand prompts stay a known limit |
| openSUSE's system ssh_config (audit 4) | Tumbleweed (10.5p1): `/etc/ssh` holds only `ssh_config.d`, the system file is `/usr/etc/ssh/ssh_config` (it includes `/etc/ssh/ssh_config.d/*.conf` and `/usr/etc/ssh/ssh_config.d/*.conf`); ssh reads it when `/etc/ssh/ssh_config` does not exist or is a dangling link, not when that one exists, even mode `000` (then it reads neither); `-F none -G` still names `/etc/ssh/ssh_known_hosts`; a `-F` file's `Include` of the `/usr/etc` file works | The vendor copy under `/usr` is included when the system file is missing |
| A key that differs from the address's (audit 4) | With `CheckHostIP yes` (default before 8.5): `Warning: the ECDSA host key for 'target' differs from the key for the IP address '172.19.0.3'` (LF), `Offending key for IP in …:5`, `Matching host key in …:1`, `Exiting, you have requested strict checking.`, `Host key verification failed.`, exit 255, strict and accept-new alike (7.6p1, 8.2p1; 9.6p1 with `CheckHostIP yes`) | `ssh_host_key_changed` |
| A revoked host key (audit 4) | `@revoked` in known_hosts: the `REVOKED HOST KEY DETECTED` banner, then `ED25519 host key for [127.0.0.1]:2722 was revoked and you have requested strict checking.` and `Host key verification failed.`, exit 255, strict and accept-new alike (10.3p1; ECDSA on 7.6p1 and 8.2p1); `RevokedHostKeys`: `Host key ED25519 SHA256:… revoked by file …` (10.3p1) | `ssh_host_key_changed` |
| `readconf.c` (audit 4, sources 7.6p1, 8.2p1, 9.6p1, 10.2p1) | Every `Include`d file gets `SSHCONF_CHECKPERM`: `fstat` of the opened file, refused when `(st_uid != 0 && st_uid != getuid()) \|\| (st_mode & 022)`; no parent-directory check; `glob(path, GLOB_TILDE)`, no match is silent, a matched file that cannot be opened (`errno != ENOENT`) fails; an included file is read as a user file (`SSHCONF_USERCONF`: a relative `Include` from `~/.ssh`, a `~` path allowed, and its `IdentityFile`/`CertificateFile` count as user-provided, so a missing one is reported at `INFO`, not `DEBUG3`) | Matches `files.rs` |
| The generated file against plain ssh (audit 5) | As a non-root user with a `Host` alias in `~/.ssh/config` and one in a root `0644` system drop-in, `ssh -G` and `ssh -F <generated> -G` agree on Debian 13 (10.0p2), Ubuntu 24.04 (9.6p1), Fedora (10.2p1), AlmaLinux 8 (8.0p1) and 9 (9.9p1), Alpine 3.22 (10.0p2), Arch (10.6p1), openSUSE Tumbleweed (10.5p1) and macOS (10.3p1) but for the pinned options and `updatehostkeys` (below); both aliases resolve; the system file is `SSHDIR/ssh_config` next to `SSHDIR/ssh_known_hosts` in every binary (nixpkgs 10.5p1 too; FreeBSD by source), openSUSE's binary alone holds a vendor path (`/usr/etc/ssh/ssh_config`); every shipped `Include` is absolute and every included file (drop-ins, Fedora/AlmaLinux `Match final all` crypto-policies link, Arch's systemd drop-in link, macOS `crypto.conf`) is root's and passes the include check | Matches; vendor fallback limited to `/etc/ssh/ssh_config` |
| `UpdateHostKeys` (audit 5) | `readconf.c` (8.5+): on by default unless `VerifyHostKeyDNS` is, or a `UserKnownHostsFile` other than `~/.ssh/known_hosts` alone is named. `-F none -G` and plain `ssh -G`: `updatehostkeys true` (every 8.5+ client; 8.0p1 and 8.2p1 `false`); with the generated file `false`. Against the harness with one of its three host keys known: plain-ssh-like options learned the other two (`UpdateHostKeys yes`, 10.3p1, a `true` command), apvm's file without the line learned none | The file ends with `UpdateHostKeys yes` for ssh's own known_hosts files |
| Debian's include rule (audit 5) | Ubuntu 9.6p1 and Debian 10.0p2 (`user-group-modes` patch, `secure_permissions`): an included file of the user's that its private group may write (`0664`) is read, `0666`/`0646` refused, and `0664` too once the group has another member; Fedora, AlmaLinux 8/9, Alpine, Arch, openSUSE refuse `0664` (upstream) [ssh.system-config-include] | apvm keeps upstream's rule; message and docs say so |
| `-G` and the terminal (audit 5) | `ssh -F none -G <host>` with stdin not a terminal prints `Pseudo-terminal will not be allocated because stdin is not a terminal.` on stderr first (8.0p1, 9.6p1, 9.9p1, 10.0p2, 10.2p1, 10.3p1, 10.5p1, 10.6p1; `ssh.c` logs it before `-G` dumps, 7.6p1–10.6p1); with `-T` stderr is empty | `-T`; the line is noise |
| Host certificates (audit 5) | An `@cert-authority` line and a certificate for another principal, or an expired one: `Certificate invalid: name is not a listed principal` / `Certificate invalid: expired` (7.6p1 first prints `key_cert_check_authority: invalid certificate`), then ssh retries the plain key: strict, `No ED25519 host key is known for … and you have requested strict checking.`, `Host key verification failed.`, exit 255; `accept-new`, the plain key is recorded (`Warning: Permanently added …`) and the call runs, exit 0 (7.6p1, 8.2p1, 9.6p1, 10.0p2 glibc and musl, 10.3p1) | `ssh_failed`; `refused_certificate` notice |
| Login banners (audit 6) | A server's `Banner` is printed as sent (`\n` lines) among ssh's own `\r\n` lines, before the outcome of authentication: then `deploy@target: Permission denied (publickey).`, `Connection closed by 172.19.0.3 port 2205` (`LoginGraceTime`), `Connection to target closed by remote host.` (the session's sshd killed; 8.2p1: `client_loop: send disconnect: Broken pipe`), or nothing of ssh's after a remote shell that printed and exited 255 (7.6p1, 8.2p1, 9.6p1, 10.0p2 glibc and musl, 10.6p1, against sshd 10.0p2) | The cause is ssh's last `\r\n` line |
| `-T` with `-G` (audit 6) | `ssh -T -F none -G` exits 0 with an empty stderr and the same output but `requesttty false` (else `auto`) on 7.6p1, 8.2p1, 8.9p1, 9.2p1, 9.6p1, 10.0p2 (glibc, musl), 10.3p1 and 10.6p1; without `-T` every one, 7.6p1 included, prints the pseudo-terminal line | — |
| `UpdateHostKeys` per version (audit 6) | `-F none -G`: `updatehostkeys false` on 7.6p1 and 8.2p1, `true` on 8.9p1, 9.2p1, 9.6p1, 10.0p2 (glibc, musl), 10.3p1, 10.6p1. 10.3p1, `-G` only: a user file with `Match final` + `UpdateHostKeys no`: plain `false`, generated file `true`; with `VerifyHostKeyDNS yes`: plain `false`, generated `true`; `Host *` + `UpdateHostKeys no`: both `false`; a `Match final` block around apvm's line forces a final pass, after which `Host <address>` matches an alias's `Hostname` (`user admin` instead of the login name) | Kept, documented |
| Every class recaptured (audit 6) | 33 failure scenarios through an apvm-like file on 7.6p1, 8.2p1, 8.9p1, 9.2p1, 9.6p1, 10.0p2 (glibc, musl) and 10.6p1 (direct and jump-host refusals, unknown, changed, revoked and address-mismatched keys, certificates, an unreadable `RevokedHostKeys`, auth failures with their explanations, connect, DNS and banner failures, SSH-1 and garbage banners, a reset, a silent server, `DisableForwarding`, `MaxSessions 0`, a bad option, a ProxyCommand's ssh): the samples' wording byte for byte, classes as the table. A ProxyCommand ssh with its own `StrictHostKeyChecking yes` prints `No … host key is known …` and `Host key verification failed.` as a ProxyJump hop does; asking nobody, the refusal alone. On 7.6p1 a hop's slow channel can read as `Connection timed out during banner exchange` (the 3 s `ConnectTimeout` bounds the banner wait) | `ssh_host_key_unknown` for the ProxyCommand case (P4.3 note) |

**Classification table** (audit 5): every message the client prints at `INFO` or above before it exits 255, from the sources of 7.6p1, 8.2p1, 8.9p1, 9.6p1 and 10.6p1 (`sshconnect.c`, `sshconnect2.c`, `ssh.c`, `readconf.c`, `clientloop.c`, `packet.c`, `kex.c`, `channels.c`, `sshkey.c`), and the system's own messages inside them. **The cause is ssh's last message** (audit 6): the last line ending with `\r\n` (how ssh logs every message; text it relays from the server, a banner or a remote startup file's stderr, ends with `\n`), lines that only sum up the one before skipped; the host key rows are read from the lines before ssh's closing `Host key verification failed.` (that whole line, the last), top to bottom; a jump host's `stdio forwarding failed` from the channel line before it; the other rows from the last message itself, top to bottom (`remote/classify.rs`; the bare `Host key verification failed.` row and the "anything else" row are the fallback), a phrase anywhere in a line unless marked "line start". "Sampled" means captured byte for byte from those clients (the classifier tests hold them), else source only. The remedy column is for P4.3.

| Message (phrase) | Versions, wording | Code | Remedy (P4.3) |
|---|---|---|---|
| `Host key for X has changed and you have requested strict checking`, the `REMOTE HOST IDENTIFICATION HAS CHANGED` banner (also after `POSSIBLE DNS SPOOFING`, or an SSHFP mismatch) | all; sampled 7.6p1–10.3p1 | `ssh_host_key_changed` | `ssh-keygen -R <name> -f <known_hosts>` once the new key is confirmed |
| `Warning: the … host key for 'X' differs from the key for the IP address 'A'` (`CheckHostIP`) | all; sampled 7.6p1, 8.2p1, 9.6p1 | `ssh_host_key_changed` | `ssh-keygen -R <A>` (the address) once confirmed |
| `… was revoked and you have requested strict checking`, `Host key … revoked by file …` | all; sampled 7.6p1, 8.2p1, 10.3p1 | `ssh_host_key_changed` | investigate; never `ssh-keygen -R` (it drops the revocation) |
| `Certificate invalid: …` (`name is not a listed principal`, `expired`; also `not yet valid`, `not a host certificate`); `Certificate lacks principal list`, `… contains unsupported critical option(s)`, `Certificate signed with disallowed algorithm` (source only) | all; sampled 7.6p1–10.3p1 | `ssh_failed` | fix the server's host certificate; never `--trust-new-host-key` (it trusts the plain key, bypassing the CA) |
| `Error checking host key … in revoked keys file …: <reason>`; `host key … not permitted by HostkeyAlgorithms` (source only) | all; sampled 7.6p1–10.3p1 | `ssh_failed` | fix the ssh_config (`RevokedHostKeys`, `HostKeyAlgorithms`) |
| `No <type> host key is known for X and you have requested strict checking` (the server, or a ProxyJump hop) | all; sampled 7.6p1–10.3p1 | `ssh_host_key_unknown` | `--trust-new-host-key` after checking the fingerprint |
| `Host key verification failed.` alone (a ProxyCommand's own ssh) | all; sampled 7.6p1–10.3p1 | `ssh_failed` | that ProxyCommand's own known_hosts (apvm's options do not reach it) |
| `<user>@<host>: Permission denied (<methods>).`, `Received disconnect from … : Too many authentication failures` | all; sampled | `ssh_auth_failed` | user, key, `authorized_keys`; kept line `Permissions 0644 for '…' are too open.`: `chmod 600` the key; `Load key "…": invalid format` / `…: error in libcrypto` (9.6p1+ on Linux): convert or replace the key |
| `timed out`: `ssh: connect to host … : Connection timed out` / `Operation timed out` (macOS, musl), `Connection timed out during banner exchange`, then `Connection to … port … timed out` (9.0+; 7.6p1 reports a silent banner as a connect timeout), a hop's `open failed: connect failed: Connection timed out` | sampled 7.6p1–10.3p1 | `ssh_timeout` | network, firewall, `connect_timeout_secs` |
| `ssh: connect to host … : <errno>` (`Connection refused`, `No route to host` / musl `Host is unreachable`, `Network is unreachable` / musl `Network unreachable`, macOS `Address family not supported by protocol family`; `Host is down`, `Permission denied`) | sampled 7.6p1–10.3p1 (glibc, musl, macOS) | `ssh_unreachable` | host, port, network |
| `ssh: Could not resolve hostname X: …` (`Name or service not known`, `nodename nor servname provided, or not known`, `Temporary failure in name resolution`, musl `Name does not resolve` / `Try again`) | sampled | `ssh_unreachable` | the host name, DNS |
| A hop: `channel 0: open failed: <reason>` then `stdio forwarding failed` (line start) (`connect failed: Connection refused` / `Name or service not known`, `administratively prohibited: open failed`) | sampled 7.6p1–10.6p1 | `ssh_unreachable`, or `ssh_timeout` when the channel line says `timed out` (kept: the channel line) | the hop's onward access (`AllowTcpForwarding`, `DisableForwarding`, the destination) |
| Before or instead of a banner: `kex_exchange_identification: …` (8.0–9.4; 9.5+ only at `VERBOSE`), `ssh_exchange_identification: …` (before 8.0), `Protocol major versions differ: 2 vs. 1`, `Bad remote protocol version identification: '…'`, `banner exchange: Connection to … : …` (9.0+, line start), `Connection closed by <ip> port <n>`, `Connection reset by <ip> port <n>` (line start) | sampled 7.6p1–10.3p1 | `ssh_unreachable` | not an SSH-2 server, or one refusing connections (`MaxStartups`, a firewall, 9.8+'s `PerSourcePenalties`: wait) |
| After a session was up: `Connection to X closed by remote host.`, `Timeout, server X not responding.`, `client_loop: …`, `Broken pipe`, `Connection reset by peer`; any exit 255 once the nonce line is out | sampled (the first two) | `ssh_connection_lost` | after a mutation, re-read (P6.2) |
| Anything else, keeping the last line that is more than a summary: `… line N: Bad configuration option: …` (before `…: terminating, N bad configuration options`), `Bad owner or permissions on …`, `Can't open user config file …`, `Unable to negotiate with … : no matching …`, `Received disconnect from … : <reason>` (before `Disconnected from …`), `channel 0: open failed: …` without a hop (`MaxSessions 0`), `RefuseConnection` (10.0+), an empty stderr (a remote shell killed by a signal) | sampled where named | `ssh_failed` | show the line |
| Noise: `Warning: Permanently added …`, `Pseudo-terminal will not be allocated …`, `…: warning: setlocale: …`, `Connection closed by UNKNOWN port 65535`, a last `…_exchange_identification: Connection closed by remote host` after other lines (7.6p1–9.4p1, after a hop or ProxyCommand), the post-quantum warnings (10.1+), `… line N: Unsupported option "…"` (every call, 7.6p1–10.6p1), `no such identity: …` (line start) | sampled | — | — |

ssh's `Host key verification failed.` ends every host key refusal (`fatal()`, so nothing of ssh's follows it but noise). A server's login banner or a remote startup file's stderr decides nothing: only ssh's own `\r\n` lines do (audit 6; a server that writes `\r\n` itself can still pass for ssh, as it controls what it sends once its host key passed). Without any line of ssh's (a remote shell that printed and exited 255 before the nonce line) the call is `ssh_failed`, its last line shown as text.

### 3.6 WordPress user facts (revision 19, from source)

| Fact | Source | Consequence |
|---|---|---|
| `--user=<v>`: digits → `get_user_by('id')` (if a login made of the same digits also exists: `Warning: Ambiguous user match …`, the ID wins); an email → by email, then by login; else by login. `WP_CLI_FORCE_USER_LOGIN` (unset by apvm, §6.1) forces a login lookup | WP-CLI 2.12.0 `Fetchers/User.php` | apvm passes the numeric ID it resolved, so the match is unambiguous; a login made of digits cannot be chosen by login (documented) |
| An unknown user ends the command: `Error: Invalid user ID, email or login: '<v>'`, exit 1 | `Fetchers/Base.php` `get_check` | Step W classifies it as `wp_user_invalid` |
| `--user` is applied on `init` at priority 0 (`wp_set_current_user`); without it WP-CLI adds `kses_remove_filters` on `init` | `Runner.php` | Plugin files and `plugins_loaded` still run as user 0; activation, deactivation and uninstall (after WordPress loads) run as the user |
| `kses_init` filters content when the user lacks `unfiltered_html` (admins have it, except under `DISALLOW_UNFILTERED_HTML`; on multisite only super admins) | WordPress 7.1.3 `kses.php`, `map_meta_cap` | With the picked user, `wp run post create` keeps raw HTML as before, except on `DISALLOW_UNFILTERED_HTML` sites (documented in §6.12) |
| `map_meta_cap` turns `install_plugins`/`delete_plugins`/`update_plugins` into `do_not_allow` under `DISALLOW_FILE_MODS`, and on multisite for anyone but a super admin | `capabilities.php` | Eligibility must not use `user_can()`: it would find no admin on those sites |
| `WP_User->allcaps` = role grants overlaid with the user's own grants, unmapped; `is_super_admin()` on multisite = login listed by `get_super_admins()`, compared exactly (`in_array(…, true)`), while `get_user_by( 'login' )` matches any case (column collation) | `class-wp-user.php` `get_role_caps`, `capabilities.php` | Eligibility reads `allcaps` (single site) or the super admin list, exactly (multisite); the multisite pick must pass the same check |
| Activation code: BackWPup 5.7.9 has no activation hook (§3.1); Imagify 2.3.6 stores `get_current_user_id()` in the `imagify_activation` transient and passes it to `do_action( 'imagify_activation' )`, whose five listeners take no argument; WP Rocket 3.24.3's activation checks `WP_CLI \|\| current_user_can( 'rocket_manage_options' )`, so it already works without a user | cached builds in `~/.apvm/cache` | No current apvm plugin breaks as user 0. D23 matches the dashboard for third-party plugins and `wp run` |

**Verified on the harness (P4.5 Step 0, 2026-11-30; `verify.sh wpuser`, all PASS):** `wpuser.current` (`--user=1 eval 'echo get_current_user_id();'` prints `1`, empty stderr); `wpuser.unknown` (`Error: Invalid user ID, email or login: 'nosuchuser'`, exit 1, empty stdout); `wpuser.ambiguous` (a login `1` next to ID 1: stdout `1`, stderr only `Warning: Ambiguous user match detected (both ID and user_login exist for identifier '1'). WP-CLI will default to the ID, but you can force user_login instead with WP_CLI_FORCE_USER_LOGIN=1.`); `wpuser.file-mods` (under `DISALLOW_FILE_MODS` the admin's `allcaps` grant all three, `user_can()` refuses `install_plugins`/`delete_plugins`, keeps `activate_plugins`); `wpuser.multisite-pick` (`get_super_admins()` = `admin`, pick `1 admin`; a site administrator: not a super admin, `allcaps` grants `install_plugins`, `user_can()` refuses it, the pick unchanged); `wpuser.multisite-case` (`site_admins` = `ADMIN`: `get_user_by( 'login', 'ADMIN' )` finds user 1, `is_super_admin( 1 )` is false, no pick); `wpuser.skip-flags` (`--user` applies with and without `--skip-plugins --skip-themes`; without `--user` the current user is 0). The `SITE_FACTS` snippet itself ran there too (the `site-facts-*.json` fixtures: pick `1 admin` on `single`, `multi`, under `DISALLOW_FILE_MODS`; a subscriber, a site administrator on `multi`, an admin whose own `install_plugins` grant is `false` (no pick; a second admin is then picked)).

### 3.7 Shared QA site profile (revision 20, captured 2026-11-30)

**How:** over SSH as the login user, from a local alias; the host, domain and site path stay out of the repo (`<qa-site>`). Commands: system reads, `sudo -n -l`, `sudo -n` as the owner and as root for `id`/`umask`/`sshd -T`/`crontab -l` only, and WP-CLI with `WP_CLI_CONFIG_PATH=/dev/null --skip-packages --skip-plugins --skip-themes`: `core version`, `core is-installed`, `core verify-checksums`, `config list --fields=name,type`, `config get` of non-secret names, `option get`, `plugin|theme list --skip-update-check`, `user list --fields=ID,roles`, one reading `eval`. No write command ran. `core version`, `core verify-checksums` and `config …` run before WordPress loads (`@when before_wp_load` in WP-CLI 2.12.0); `core is-installed`, `option get`, the list commands and `eval` boot WordPress with plugins and themes skipped, which is not proven write-free. No secret value was printed: DB credentials, salts and the two license constants were listed by name only; `DB_HOST` and the table prefix were compared on the server (yes/no). The sudo header and nginx files shown to the terminal held the hostname and domain; neither is recorded.

| Area | Fact |
|---|---|
| OS, tools | Ubuntu 24.04 LTS, x86_64; `/bin/sh` → dash; `LANG=C.UTF-8`. GNU coreutils 9.4 (`stat`, `mktemp`, `df`, `sha256sum`), findutils 4.9, `shasum`, `openssl`, `runuser`, `timeout`, `unzip`, `rsync`, `tar`. APT: Ubuntu + `ppa:ondrej/php` (a git-core PPA is present but `Enabled: no`) |
| Web | nginx 1.24 (workers `www-data`); vhost: `client_max_body_size 500M`, `try_files $uri $uri/ /index.php?$args`, PHP through `snippets/fastcgi-php.conf` to the php8.5-fpm socket; port 80 serves the site without a redirect |
| PHP | **Web: PHP-FPM 8.5**, pool `www` as `www-data:www-data`, `pm = dynamic`, `pm.max_children = 70`. **CLI (WP-CLI): PHP 8.3** (`update-alternatives` php → 8.3, manual), `memory_limit -1` |
| PHP ini (FPM) | OPcache on, `validate_timestamps=1`, `revalidate_freq=2`, `enable_cli=0`, JIT off, `interned_strings_buffer` 16 (CLI 8); `memory_limit 256M`, `post_max_size 128M`, `upload_max_filesize 100M`, `max_execution_time 300`, `max_input_vars 5000`, `display_errors Off`, `log_errors On`; `date.timezone UTC`; no `disable_functions`, no `open_basedir`. Extensions (both versions): the usual WordPress set plus imagick, igbinary, redis, intl, zip; FPM 8.5 also lists `cgi-fcgi`, `lexbor`, `uri` |
| DB | MySQL 8.0 on the same host over the local socket (`DB_HOST` localhost); `utf8mb4`, empty collate, prefix `wp_`; no object-cache drop-in |
| WordPress | 7.2-RC3 through WordPress Beta Tester (RC stream: it moves), single site, `en_US`, `timezone_string` empty with `gmt_offset 0`, environment type production, permalinks `/%year%/%monthnum%/%day%/%postname%/`, https siteurl = home. Users: ID 1 administrator, ID 2 subscriber |
| wp-config | `WP_DEBUG` and `WP_DEBUG_LOG` true, `WP_DEBUG_DISPLAY` false, `FS_METHOD` `direct`, `DISABLE_WP_CRON` true; undefined: `DISALLOW_FILE_MODS`, `DISALLOW_FILE_EDIT`, `WP_CACHE`, `WP_PLUGIN_DIR`, `WP_CONTENT_DIR` |
| Plugins, themes | 11 plugins (8 active); P13's `plugins.lock` lists those that matter to apvm or WP-CLI; `akismet`, `hello.php` and the 4 themes (`twentytwentyfive` active) are the ones the 7.2-RC3 core zip ships. `mu-plugins/` exists, empty. Drop-in `db.php`: a **symlink** to Query Monitor's copy |
| WP-CLI | 2.12.0 phar `/usr/local/bin/wp`, `root` `0755`, `#!/usr/bin/env php` |
| Files | Owner `www-data:www-data` everywhere. Modes **`0777`** (site root, wp-config.php, wp-content, plugins, themes, uploads, upgrade, every plugin entry), except what PHP-FPM created later: files `0644`, dirs `0755` (debug.log, backup and restore output in uploads), so FPM's umask is effectively `022`. `/var/www/html` `www-data:www-data` `0777`, `/var/www` `root:root` `0777` |
| SSH | OpenSSH 9.6; configured: key-only (`PasswordAuthentication no`, `KbdInteractiveAuthentication no`), `UsePAM yes`, `AcceptEnv LANG LC_*`; everything else is 9.6's default |
| Login user | `ubuntu` (1000:1000), bash, umask `0002`; groups `sudo`, `www-data`, `root`, `adm`, plus Ubuntu's defaults (`audio cdrom dialout dip floppy lxd netdev plugdev video`) |
| sudo | 1.9; `sudo -n -l` rule shape: `(ALL : ALL) ALL` plus `(ALL) NOPASSWD: ALL`, Defaults incl. `use_pty`, `!log_allowed`. `sudo -n -u www-data -g www-data` works: HOME `/var/www`, umask `0002`. `www-data`: home `/var/www`, shell nologin |
| `/tmp` | `1777`, on the root filesystem, which is 85 % full |

**What it means for apvm:** identity `www-data:www-data` through `sudo -n` (owner ≠ login user; the root rule is never used); `o+w` is reported on nearly every entry and never changed (D6); files apvm creates as `www-data` get the identity's umask (`0002`), not FPM's; WP-CLI's PHP (8.3) is not the site's (8.5); OPcache revalidates every 2 s (D24's note is harmless); the `db.php` symlink loads under `--skip-plugins` (§3.5); staging's free-space check (§6.6) matters on a disk this full.

**Checked afterwards (read-only):** `wp-content/debug.log` is still `www-data:www-data` `0644`, last written hours before the capture; no file of the login user under the site or `/tmp` is newer than the capture's start.

**Measured on the mirror (P13.3), not on QA (loading plugins can write):** `wp plugin list --format=json` with plugins loaded and `WP_DEBUG` on prints the JSON as its only stdout line, stderr empty.

**Not verified:** root's SSH keys; firewall rules.

---

## 4. Concepts

### 4.1 Inventory

```
defaults.ssh ──► servers[] (host + ssh overrides) ──► sites[] (server + WP path + url + execution settings)
                                                        ▲
                                                 groups[] (named lists of sites)
```

Effective SSH settings = built-in → `defaults.ssh` → `server.ssh` (field by field) → `~/.ssh/config` for anything apvm does not pass.

### 4.2 Targets

`--site a,b` · `--group qa` · `--server eu-1` · `--all-sites`. Flags are repeatable (union), kept in inventory order and de-duplicated. Sites with the same `path` on the same ssh destination (`host`, `port`, `user`, `proxy_jump`, `ssh_config_file`, compared exactly as apvm passes them to ssh; unset ≠ a value) → warning (revision 10); P6.4's probe-time realpath key covers the rest. An empty selection, or one that matches no site, is an error, never "everything"; a selected group or server that adds no site → warning. Settings resolve with their source: SSH field by field (server → `defaults.ssh` → built-in: connect timeout 15 s, multiplex on, program `ssh`; otherwise left to ssh_config), site settings from the site, else built-in (§7).

### 4.3 Plugin selection

- `<SLUG>…`: WP-CLI `name`, cross-checked with `file`.
- `--project NAME`: every installed member of an apvm project's family, e.g. `backwpup` → `backwpup` + `backwpup-pro`.
- `--all [--exclude …]`: every regular plugin installed on each site.
- `must-use`/`dropin` are never selected; naming one explicitly is **blocked**.

### 4.4 Run lifecycle (state machine)

```
Resolving ──invalid input──────────────────────────────────────────► Error (exit 1)
   │ targets + sources resolved (zips inspected locally)
   ▼
Preflight ── per site, parallel: connect → probe → read plugins (+ variant markers, + the planner's pending reads)
   │           unreachable/unsupported site, or any failed read ⇒ that site Failed; others continue
   ▼
Planned ── pure planner per site ──► --dry-run: print plan ──► exit 0 (1 if anything is blocked or a site failed its preflight)
   ▼
Confirming ── needed & no -y: TTY → ask once; non-TTY → Error "pass -y" (exit 1)
   │ declined ⇒ "Aborted. Nothing changed." (exit 0, like `apvm cache clear`)
   ▼
Binding ── build sources only: build once (cache-aware) → inspect → slug == declared
   ▼
Applying ── per site parallel: acquire site lock → steps sequential, each verified → release lock
   ▼
Reported ── table / --json + run log ──► exit 0 if every item is done/no-op/skipped, else 1
```

Per item: `Planned → Running(i) → Verifying(i) → … → Done`; a verification mismatch → `Failed{step, observed}`; a transport loss or timeout, or its start not seen → re-read → `Done | Unknown`, and a boot check that did not complete → `Unknown` (either way the site's later steps stop, §6.1 item 7); stopped before its first step (an unmet prerequisite, a command the session refused) → `Blocked`, after it → `Failed`.

### 4.5 Outcomes and codes

| Outcome | Meaning | Exit |
|---|---|---|
| `done` | Changed and verified | 0 |
| `no-op` | Already in the requested state | 0 |
| `skipped` | On purpose (`--if-installed skip`; "not installed" for deactivate/uninstall/delete) | 0 |
| `blocked` | Not attempted: no step of the item ran (a precondition failed, or it was stopped before its first step) | 1 |
| `failed` | Attempted, incomplete or not verified: a step's verification says it did not happen (step, exit code, stderr excerpt), or the item was stopped after a step ran (a guard, a halt, drift, a failed read, a command the session refused); `steps_done` lists what its verified steps changed | 1 |
| `unknown` | The state after a mutation is not known: the re-read failed or cannot tell, or the connection was lost or timed out, or its start was not seen, and the re-read does not show the expected state or cannot confirm it (a reset), so the command may still be running; or a boot check that did not complete | 1 |

Stable codes (CLI `--json`, NAPI `code`):

| Area | Codes |
|---|---|
| SSH | `ssh_missing` (also: a program that cannot report OpenSSH's `-G` defaults), `ssh_auth_failed`, `ssh_host_key_unknown`, `ssh_host_key_changed`, `ssh_unreachable`, `ssh_timeout`, `ssh_connection_lost` (rev 16: exit 255 after the script started; the command may have run in part), `ssh_failed` (rev 16: exit 255 for a reason apvm does not recognize, or a host key refused for a reason neither trusting new keys nor removing the known one fixes: an invalid host certificate, an unreadable `RevokedHostKeys` file, a ProxyCommand's own ssh; the kept line says which) |
| sudo / identity | `sudo_missing`, `sudo_password_required`, `sudo_not_allowed`, `sudo_requiretty`, `owner_is_root`, `plugins_dir_mismatch`, `probe_failed` (P4.2: a probe step printed what apvm cannot read with certainty, or `runuser` failed) |
| WordPress | `wp_cli_missing`, `not_wordpress`, `wp_not_installed`, `plugins_dir_not_writable`, `multisite_unsupported`, `wp_user_missing` (no eligible administrator, §6.16), `wp_user_invalid` (the site's `wp_user` does not exist or is not eligible) |
| Execution | `site_locked`, `insufficient_space`, `upload_corrupted`, `staging_failed` (P8.1: a staging command failed or printed what apvm cannot read, the temporary directory is one another account could change, or the probe's checksum tool is not an absolute path), `wp_command_failed`, `verification_failed`, `state_drifted`, `outcome_unknown`, `health_check_failed`, `timeout`, `file_mods_disallowed` |
| Ownership / variants | `ownership_unfixable`, `variant_conflict` (two variants of one slug, or two siblings activated together without `--keep-siblings`) |
| Input | `package_invalid`, `refused_command`, `confirmation_required`, `invalid_input`, `inventory_invalid`, `inventory_unsupported` (a newer inventory this build cannot read), `inventory_read_only` (a change to a newer inventory), `inventory_io` (the inventory file, its lock or its directory cannot be read, written, locked or created, or is not a regular file), `inventory_locked` (another process held the inventory lock for the whole 10 s wait), `inventory_changed` (the file changed since it was loaded; a guarded save wrote nothing; or a `server remove` whose server, sites or their groups changed during the confirmation), `internal_error` (a JSON document could not be built, or a background task panicked; not expected to happen, it replaces a panic) |
| Plan (P6.1) | `not_installed` (activate/reset of an absent plugin), `already_installed` (`--if-installed fail`), `unmanaged_plugin` (a must-use plugin or drop-in named), `dependency_cycle` (activated plugins require each other in a cycle), `requirements_unmet` (P8.2: a package's `Requires PHP` / `Requires at least` above the site's, §6.7) |
| Status | `expectation_not_met`, `undetermined` (also: a switch whose sibling's state cannot be read) |

---

## 5. Command reference

Every command below is a thin front end over an `apvm-sites` API (§8.1); §11 lists the NAPI equivalents. Global `--verbose` (existing) works everywhere.

### 5.1 Shared argument groups

**TARGETS** — which sites. At least one is required; flags are repeatable, accept comma lists, and combine as a union.

| Argument | Selects |
|---|---|
| `-s, --site <ID>[,<ID>…]` | Sites by id |
| `-g, --group <ID>[,<ID>…]` | Every site of a group |
| `--server <ID>[,<ID>…]` | Every site on a server |
| `--all-sites` | Every site in the inventory |

**PLUGINS** — which plugins on each site. Exactly one form.

| Argument | Selects |
|---|---|
| `<SLUG>…` | Plugins by WP-CLI slug (`backwpup-pro`, `wp-rocket`, `akismet`, …) |
| `--project <NAME>` | Every installed plugin of an apvm project (`backwpup` → `backwpup` and/or `backwpup-pro`) |
| `--all [--exclude <SLUG>[,<SLUG>…]]` | Every regular plugin installed on each site (never must-use/drop-ins) |

**RUN** — options shared by every command that changes a site.

| Argument | Meaning |
|---|---|
| `--dry-run` | Print the plan; change nothing |
| `-y, --yes` | Skip the confirmation (required when stdin is not a terminal) |
| `--json` | Machine-readable report (`"schema": 1`) |
| `-j, --jobs <N>` | Sites processed in parallel (default 4; at most 4 per server) |
| `--lock-wait <SECS>` | How long to wait for a busy site lock (default 60). Comes with the lock: P6.4 (lib), the flag in `RunArgs` with P7.2 |
| `--allow-file-mods` | Proceed on sites that set `DISALLOW_FILE_MODS` (§6.7). Only on the file-changing verbs: install (P8.3/P8.6), uninstall, reset, delete (P7.3; rev 15: reset deletes translation files) |

### 5.2 Inventory commands (no SSH, except `add`'s connection test and `test`)

**`apvm server` — SSH hosts**

| Command | Arguments | Notes |
|---|---|---|
| `server defaults` | `[--user <USER>] [--port <N>] [--key <PATH>] [--connect-timeout <SECS>] [--jump <[USER@]HOST[:PORT]>[,…]] [--known-hosts <PATH>] [--ssh-config <PATH>] [--ssh-binary <PATH>] [--multiplex \| --no-multiplex] [--unset <FIELD>]… [--json]` | No flags = show. `--key` is the **one main key** |
| `server add <ID>` | `--host <HOST> [--user <USER>] [--port <N>] [--key <PATH>] [--connect-timeout <SECS>] [--jump <[USER@]HOST[:PORT]>[,…]] [--known-hosts <PATH>] [--ssh-config <PATH>] [--multiplex \| --no-multiplex] [--name <TEXT>] [--notes <TEXT>] [--no-test] [--trust-new-host-key]` | Tests SSH by default; `--key` overrides the default key for this server; `<HOST>` may be an `~/.ssh/config` alias |
| `server edit <ID>` | the `add` flags (except `--no-test` and `--trust-new-host-key`: an edit never connects, rev 18) + `[--unset <FIELD>]…` | `<FIELD>` is the flag's name (comma lists allowed); the host cannot be unset; setting and unsetting one field is refused; an empty value is refused with `to clear it: --unset <field>` |
| `server list` | `[--json]` | |
| `server show <ID>` | `[--json]` | Shows the effective (merged) SSH settings |
| `server remove <ID>` | `[--cascade] [-y]` | Refused while sites use it, unless `--cascade`. Asks first; without a terminal `-y` is required (`confirmation_required`). If the server, its sites or their groups change while the prompt is open, nothing is removed (`inventory_changed`) |
| `server test <ID>…` | `[--trust-new-host-key] [--json]` | SSH, login user, groups, and where sudo, runuser, a checksum tool and `wp` are (read-only; no sudo runs) |

**`apvm site` — WordPress installs on servers**

| Command | Arguments | Notes |
|---|---|---|
| `site add <ID>` | `--server <ID> --path <WP_ROOT> [--url <URL>] [--wp-cli "<CMD>"] [--run-as auto\|login\|<USER>] [--owner auto\|<USER>[:<GROUP>]] [--ownership mirror\|check\|off] [--plugins-dir <PATH>] [--allow-root] [--tmp-dir <PATH>] [--timeout <SECS>] [--wp-user <LOGIN\|EMAIL\|ID> \| --no-wp-user] [--group <ID>]… [--name <TEXT>] [--notes <TEXT>] [--no-test] [--trust-new-host-key]` | Probes the site by default (§6.2) |
| `site edit <ID>` | the `add` flags (except `--no-test` and `--trust-new-host-key`: an edit never connects, rev 18) + `[--unset <FIELD>]…` | |
| `site list` | `[--server <ID>] [--group <ID>] [--json]` | |
| `site show <ID>` | `[--json]` | |
| `site remove <ID>` | `[-y]` | Also leaves its groups |
| `site test` | `[<ID>…] [TARGETS] [--trust-new-host-key] [--json] [-j <N>]` | Full read-only probe, including the WordPress user apvm would act as (§6.16) |
| `site unlock <ID>` | `[-y]` | Removes a stuck site lock after showing its holder |

**`apvm group` — named lists of sites**

| Command | Arguments | Notes |
|---|---|---|
| `group add <ID>` | `[<SITE>…] [--notes <TEXT>]` | |
| `group edit <ID>` | `[--add <SITE>]… [--remove <SITE>]… [--notes <TEXT>] [--unset notes]` | `--unset notes` added in P2.3 (an empty `--notes` is refused, as for `server`/`site`) |
| `group list` | `[--json]` | |
| `group show <ID>` | `[--json]` | |
| `group remove <ID>` | `[-y]` | The sites stay |

### 5.3 Plugin commands (`apvm wp`)

**Read-only** (no confirmation, no lock):

| Command | Arguments | Notes |
|---|---|---|
| `wp list` | `TARGETS [<SLUG>… \| --project <NAME>] [--status active\|active-network\|inactive\|must-use\|dropin] [--json] [-j <N>]` | Every plugin per site, variants annotated |
| `wp status` | `TARGETS PLUGINS [--expect installed\|absent\|active\|active-network\|inactive] [--version <VERSION>] [--variant <VARIANT>] [--ownership] [--json] [-j <N>]` | One row per site × requested plugin, absent ones included. With `--expect`/`--version`/`--variant` it is an assertion (§5.5, §6.15). `--ownership` lands with P7.4 |
| `wp is-installed` | `TARGETS <SLUG>… [--quiet] [--json]` | = `status --expect installed` |
| `wp is-active` | `TARGETS <SLUG>… [--network] [--quiet] [--json]` | = `status --expect active` (`active-network` with `--network`) |

**Mutating** (plan → confirm when needed → apply → verify → report):

| Command | Arguments | Notes |
|---|---|---|
| `wp install` | `TARGETS SOURCES [--if-installed fail\|skip\|replace\|reinstall \| --force] [--activate [--network] [--keep-siblings]] [--no-health-check] RUN` | **SOURCES** (at least one): `[<PLUGIN> <GIT_REF> [--variants <VARIANT>[,<VARIANT>]] [-v\|--ver <VERSION>] [--no-cache]]` and/or `[--zip <FILE>]…`. Default `--if-installed fail`; `--force` = `replace` |
| `wp activate` | `TARGETS PLUGINS [--network] [--keep-siblings] [--no-health-check] RUN` | An active sibling is switched off first unless `--keep-siblings` |
| `wp deactivate` | `TARGETS PLUGINS [--no-load] RUN` | `--network` is derived from the observed state; `--no-load` is for a plugin that crashes WordPress |
| `wp uninstall` | `TARGETS PLUGINS RUN` | Deactivate → uninstall: data + files |
| `wp reset` | `TARGETS PLUGINS [--activate [--keep-siblings]] RUN` | Deactivate → `uninstall --skip-delete`: data only, files kept [→ activate; an inactive plugin's activation switches an active sibling off unless `--keep-siblings`] |
| `wp delete` | `TARGETS PLUGINS RUN` | Deactivate → delete: files only, data kept |
| `wp ownership` | `TARGETS PLUGINS [--fix] RUN` | Check owner/group/group bits; `--fix` repairs (§6.8) |
| `wp run` | `TARGETS [--timeout <SECS>] [-y] [--json] [-j <N>] [--lock-wait <SECS>] -- <WP-CLI ARGS>…` | Any WP-CLI command, safely (§6.12) |

Confirmation is asked for `uninstall`, `reset`, `delete`, `install` with `replace`/`reinstall`, any variant switch, `ownership --fix` that needs root, and `wp run` commands that are not read-only.

### 5.4 Existing commands touched

| Command | Change |
|---|---|
| `apvm info <PLUGIN>` | Also shows each variant's slug and marker |
| `apvm build` | Behavior unchanged; its source arguments become the shared `SourceArgs` used by `wp install` |
| `apvm list`, `cache`, `config`, `skill`, `update`, `uninstall` | Unchanged |

### 5.5 Exit codes

| Code | When |
|---|---|
| 0 | Every item done / no-op / skipped; `status`/`is-*` expectations all met; a declined confirmation ("Aborted. Nothing changed."); `wp run` with one target returns WP-CLI's own code |
| 1 | Any item blocked / failed / unknown; an expectation definitively not met; any other error (`status`/`is-*`: **only** "not met") |
| 2 | Invalid arguments (clap); `status`/`is-*`: any refusal before connecting (unknown site/group/server, missing or invalid inventory, unknown project or variant, refused slug, `--expect absent` with `--version`/`--variant`) |
| 3 | `status` / `is-*` only: some target could not be checked (unreachable, probe failed, unknown variant, a plugin `--all` cannot select under an assertion) and nothing was definitively not met |
| 255 | `wp run` with one target only: apvm could not run the command (SSH, probe, lock, refused), or did not see it end (a timeout or a lost connection: it may have run in part, the outcome is unknown). WP-CLI's own 255 arrives as 254 (§6.1) |

### 5.6 What the user sees

```
$ apvm wp install backwpup 123 --variants pro-en -g qa --activate --force
Source   backwpup pro-en · PR #123 (built after confirmation; cache used when possible)
Targets  3 sites (group qa)

Plan
  SITE     PLUGIN        NOW                        ACTIONS
  shop     backwpup-pro  —  (backwpup free: active) switch: deactivate backwpup → install → activate
  blog     backwpup-pro  pro-de 5.7.6 · active      replace files pro-de → pro-en (data kept, stays active)
  ftpsite  backwpup-pro  —                          install → activate  (as ftpuser:www-data)
  note: add --keep-siblings to keep backwpup (free) active next to pro on shop

Apply 3 changes on 3 sites? [y/N] y
Building backwpup pro-en from PR #123 … cache hit (a612005)

Results
  ✓ shop     backwpup-pro  backwpup deactivated · installed pro-en 5.7.7 · activated · boots · www-data:www-data
  ✓ blog     backwpup-pro  replaced pro-de 5.7.6 → pro-en 5.7.7 · active · boots
  ✓ ftpsite  backwpup-pro  installed pro-en 5.7.7 · activated · boots · ftpuser:www-data g+rw
3 done · log: ~/.apvm/logs/sites/2026-10-09T10-22-31Z-install.log
```

```
$ apvm wp status -g qa backwpup-pro --expect active --variant pro-en --version 5.7.7
  SITE     PLUGIN        STATE     VERSION  VARIANT  CHECK
  shop     backwpup-pro  active    5.7.7    pro-en   ✓
  blog     backwpup-pro  inactive  5.7.7    pro-en   ✗ expected active
  ftpsite  backwpup-pro  ?         ?        ?        ? ssh_timeout
exit 1

$ apvm wp is-active -s shop backwpup-pro --quiet && echo "pro is active"
$ apvm wp run -s shop -- option get siteurl          # one site: raw output, WP-CLI's exit code
https://shop.example.com
$ apvm wp run -g qa -- cache flush                   # not read-only → plan + confirmation
Run `wp cache flush` on 3 sites (may write)? [y/N]
```

---

## 6. Algorithms

### 6.1 Remote execution contract

1. **Typed scripts.** A `Script` is built from compile-time literals and quoted values (POSIX single quotes, `'` → `'\''`). Every command in it gets `</dev/null` so nothing consumes the script stream. Every script is one brace group `{ … }` whose first command is `LC_ALL=C; export LC_ALL`: the shell parses the whole group before running any of it, so a script cut short at its end (a dropped connection) is a syntax error that runs nothing, never a partial last command (P3.1 audit: a cut `… search-replace a b` lost its trailing `--dry-run` and ran). `LC_ALL=C` makes sudo and coreutils messages are the English ones the classifiers match (sudo keeps `LC_ALL` for the command, §3.5).
2. **Framing.**
   `{ LC_ALL=C; export LC_ALL⏎printf '\n%s\n' '<nonce>'⏎<guard: 2 lines, item 7>⏎cd / && <s1> </dev/null [&& <s2> </dev/null …]; rc=$?; kill -KILL $apvm_w $apvm_t 2>/dev/null; [ "$rc" -eq 255 ] && rc=254; exit "$rc"⏎}`
   - One private `frame()` writes the group, prelude, nonce and epilogue; later phases add typed statements (`remote/statement.rs`: a `'static` program plus quoted `Word`s, run as the identity, as root or as the login user), never hand-written framing. Statements are chained with `&&`, so `rc` is the first failing status. Upload scripts use the same frame on one line, `{ …; …; }`.
   - Only stdout after the line exactly equal to the per-call random nonce is parsed, which ignores `.bashrc`/MOTD noise. The newline printed before the nonce keeps noise without a final newline from gluing onto the nonce line (rev 15). No nonce line → `PayloadError::NonceMissing` (never "no output"); a call that did not end with an exit status (timeout, transport loss, signal) → `PayloadError::Interrupted`; capped stdout → `PayloadError::Truncated`. A script whose start a login shell ate may still have run, and a timeout before the nonce was seen does not prove it never starts: after a mutation or a boot check, `NonceMissing` (`ScriptNotRun`) and `Timeout { started: false }` are treated like a transport loss (re-read, in flight, item 7). Only the session's own refusals (`wp_user_missing`, `invalid_input`) prove nothing was sent. When the eaten start leaves the rest inside a quote (the usual case), nothing runs: the shell waits for the close on the stdin held open (item 3), so every call on such a server waits out its full timeout instead of failing at once (accepted: such startup files break any `ssh host cmd` use).
   - 255→254 makes a real 255 always mean an SSH failure. 254 = remote exit 255: a PHP fatal before WordPress loads, or during activation. Once WordPress has loaded, its default fatal-error handler exits **1** (§3.5). Fatals are never detected by 254 alone, nor by WordPress's message, which a site can change.
   - `cd /` keeps a project `wp-cli.yml` out of play (only a root-owned `/wp-cli.yml` could still apply); `--path` and `--url` are always explicit.
3. **Delivery** (D3):
   - **Stdin mode** (everything except uploads): remote command `sh -s`; script bytes on stdin, which then stays open until the call's output ends (its EOF is the guard's "channel closed", item 7). The login shell sees only `sh -s`.
   - **Upload mode:** stdin carries the zip, so the script is the remote command `sh -c '<script>'`.
     - A distinct `UploadScript` type accepts values matching `^[A-Za-z0-9._/+-]+$` only (paths and names). That excludes the `'` and backslash that fish reads as escapes inside single quotes. P0 showed every other printable ASCII character survives all five login shells, so the allowlist keeps a margin.
     - Its templates are single-line (csh/tcsh reject newlines in quotes) and contain neither `\\` nor `\'`.
     - With these rules the quoting survives sh, bash, dash, zsh, fish and tcsh login shells (P0).
4. **Identity prefix** (§6.2): empty, `sudo -n -u U -g G --`, `sudo -n -u U --`, or `runuser -u U -g G --` (root login without sudo). Every value is quoted, validated names included. No shell parses data under sudo or runuser; the one shell there is the probe's constant directory walk (§6.2 step H, P4.2 audit 2: `env -u BASH_ENV -u ENV -u CDPATH sh -c '<constant>' sh <params…>`, data only as positional parameters). It needs no new sudo grant: identity rules must be `NOPASSWD: ALL` already, since apvm runs `env` there, which runs any program. It runs as root only when the site's `allow_root` makes root the identity, never through the closed root set. Root-level commands run under `sudo -n -u root --` (a sudoers `runas_default` would otherwise change the user) and form a **closed enum**: `stat` only (the probe's fallback); apvm never changes anything as root (§6.8, P6.3 audit). Ids always carry `+`: GNU chown, chgrp and find resolve a bare number as a user/group *name* first (a user named `1001` would win).
5. **Hermetic WP-CLI.** Every WP-CLI call is `<prefix> env -u <18 variables> WP_CLI_CONFIG_PATH=/dev/null PAGER=cat <wp_cli> --skip-packages --exec='umask(umask() & ~0<g>);' [--allow-root] --path=… --url=… <args>`:
   - `env -u` removes what makes WP-CLI 2.12 or PHP load code, run another program or behave differently when set for the identity (the 2.12.0 phar's `getenv` calls and `bin/wp`): `PHPRC`, `PHP_INI_SCAN_DIR`, `WP_CLI_{ALLOW_ROOT, CACHE_DIR, CUSTOM_SHELL, EARLY_REQUIRE, FORCE_USER_LOGIN, PACKAGES_DIR, PHP, PHP_ARGS, PHP_USED, REQUIRE, RUNTIME_ALIAS, SSH_BINARY, SSH_PRE_CMD, STRICT_ARGS_MODE}`, `WP_CONFIG_PATH`, `EDITOR`. sudo's `env_reset` already drops them; login and `runuser` identities did not. `PAGER=cat`: WP-CLI runs the pager for `help` even when not on a terminal. GNU, busybox and BSD `env` all take `-u`.
   - Arguments cannot set WP-CLI global parameters other than the §6.12 overrides: WP-CLI reads globals anywhere, even after the subcommand and after `--` (verified: `--require=` and `--exec=` ran code there). A `--url=…` override must be a valid site URL.
   - `--allow-root` is explicit, set by P4.2 exactly when the identity's uid is 0.
   - `WP_CLI_CONFIG_PATH=/dev/null` keeps the identity's `~/.wp-cli/config.yml` out. It could hold `require:` files or command defaults such as `plugin uninstall: deactivate: true`.
   - `--skip-packages` keeps installed WP-CLI packages out.
   - P0 showed both run code on every call, even with `--skip-plugins` (§3.5).
   - `--exec` relaxes, inside the WP-CLI process, only the group bits `P` grants (`<g>` = `P & 070`, constant digits). So WordPress keeps setgid and group bits at creation, and the identity's own "other" bits stay: a `0027` identity is never made world-readable.
   - It is needed because the default umask differs by login path: `0002` via Debian's `pam_umask`, `0022` under `runuser` (§3.5).
   - Staging needs neither: `mktemp -d` always creates `0700`, and the staged zip never reaches the site.
6. **Limits:** stdout 8 MiB, stderr 1 MiB (with a truncation flag), drained to the end so the child never blocks; a timeout or a dropped call kills the child's whole process tree (`apvm-process`), and every child is recorded in the caller's `ProcessScope`, so napi kills it at `process.exit()` (rev 15).
7. **Timeouts:** `ConnectTimeout` 15 s; `ServerAliveInterval=15`, `ServerAliveCountMax=4` (a shared connection, P3.4: 10 s × 3, so a dead master is given up after 30 to 40 s while a shorter blip, a Wi-Fi roam or a VPN reconnect, does not cut the long calls riding it; 5 s × 3 did, audit round 2); per command 300 s, install 900 s, `wp run --timeout`. A timed-out or lost mutation → re-read → done, else `unknown` (`outcome_unknown`), never `failed`; a reset (its state is the one it found, so the re-read cannot confirm it) → `unknown`. Whatever the re-read shows, the remote command may still be running (the remote guard below ends it only once the channel closes, or at the deadline on a dead connection) and change the state later, so the site's later steps do not run (their items stop with `outcome_unknown`: `blocked`, or `failed` once a step ran); no further command is sent to it in that run, lock release and staging cleanup included (§6.4 Always-run exception).
   - **Remote guard** (rev 20 follow-up, `remote/guard.rs`): sshd signals nothing in a session without a pty, so killing the local ssh (timeout, dropped future, `kill_all`) left `sh -s` and its `sudo … wp`/`grep` running (verified, direct and multiplexed: a killed mux client closes the channel too). Every stdin script starts two watchers before its commands: `exec 3<&0; apvm_w=$( { { exec >/dev/null; exec cat <&3; } & echo "$!"; exec >/dev/null; wait "$!" && <end>; } … & )` fires on EOF (the channel closed), `apvm_t=$( { { …; exec sleep <timeout + 5>; } …; } … & )` on a connection that died silently (after the local timeout, so a live call is always ended and reported locally). `<end>` = `trap '' TERM; kill -TERM 0; sleep 5; kill -KILL 0`: the session's process group (sshd's `setsid`), sudo relaying `SIGTERM` to its command. Each watcher prints its child's pid on the substitution (the child drops the substitution with a bare `exec >/dev/null` and `exec`s, so `$!` is the command and no shell keeps a saved copy of the pipe open), and the epilogue `SIGKILL`s both children (pids unquoted: an empty quoted operand makes dash/ksh93 `kill` signal neither; a brace group, not `( … ) &`, whose extra yash fork kept the substitution open): the watchers' `wait` returns non-zero and they exit unfired. Never signal a watcher: a `SIGTERM` trap lost the race with `wait` (arrived just before it blocked; watcher + `cat`/`sleep` outlived the call in ~1 % of runs on macOS bash 3.2 and ksh93, CI and local), and a `SIGTERM` reaching the child between fork and exec is dropped by its inherited handler (dash, busybox ash). A watcher fires only on status 0, so a `PATH` without `cat`/`sleep` leaves the script unguarded, never killed. fd 3 is never closed, not even per command (`3<&-`): any redirection of it makes bash 3.2 abort a command of 100+ words. Uploads carry none: `tee` ends on the closed channel's EOF; a connection that died silently blocks it until sshd's own keepalive (`ClientAliveInterval`, if set) or TCP gives up (accepted). Measured on the harness (bash/dash/zsh/fish/tcsh logins, sudo `use_pty`, runuser, mux on/off): the blocked command is gone < 1 s after a cancel, at the deadline on a frozen client; the guard's last `sleep` 5 s later. Rejected: `ssh -tt` (echoes the script with the nonce, CRLF, stderr merged into stdout); `timeout(1)` (no cancel signal, busybox syntax differs, `sudo -u root timeout` is outside the closed root set).
8. **Retries:** reads only, on transport failures only, twice (1 s, 3 s). Mutations never.
9. **Multiplexing (Unix, P3.4):** only for a server reached directly: `ssh -G` (the generated file and the destination) runs as for a call (remote command `sh -s`) and as for a master (`-N`), since OpenSSH 10's `Match command`/`Match sessiontype` can tell them apart (audit round 4, verified on 10.3p1); when either shows a `proxyjump` or `proxycommand`, multiplexing is off (`NoMultiplexing::Proxied`), and when their host, user, port or control path differ too (`SessionDependent`); the verdict is reused 30 s per configuration (`Match exec` runs twice per check) (Proxied: audit round 3: with `ControlPersist` ssh sends a proxy's stderr to `/dev/null`, so a jump host's unknown key, refused login or unknown name would read as nothing, and `accept-new` hop notices would be lost; verified on 10.3p1). A call's file says `ControlMaster no` and `ControlPath "<control_dir>/<tag>%C"` (`%` doubled, `${` refused): it rides a live master, else opens its own connection, and never becomes a master. Before a call (under its configuration's process-wide gate) apvm connects to the call's socket (its path as `ssh -G` expands it) and waits up to 3 s for the master's hello (audit round 5: `ssh -O check` first reads the whole ssh_config, so a slow `Match exec` or DNS lookup made a live master look stuck); with no master there, a starter `ssh -F <file> -N <destination>` with `ControlMaster auto` and `ControlPersist 15s` authenticates, forks the master (own session, `/dev/null` stdio) and exits at once, running nothing on the server (audit round 3: `true` kept a ForceCommand's side effects and the master's carrier in the starter's tree longer). So no call's process tree holds the shared connection (audit round 2). A starter exiting 255 is the call's failure (its stderr, classified); its stderr, even a timed-out one's, is put before the call's (host key notices). Calls with the same options share one gate in the process (any transport); those that waited while a start failed (255, no answer in time, a stuck master) take that result, without its host key notices, instead of trying again; a starter that lost the race to another process's master (ssh's `ControlSocket … already exists` line) is stopped on that line and the check repeated (audit round 4: it would wait as a plain `ssh -N` until killed); a starter's 255 that classifies as `ssh_failed` (a master that could not link its socket) lets the call run on its own connection; a start's time and the lock wait come before the call's own timeout. Keep-alives 10 s × 3 (item 7). After a call that timed out before its script started, `ssh -O stop`. A stopped or wedged master says no hello (a connection to its socket stays queued), and a call that meets it hangs before OpenSSH 9.6 (audit round 4, 8.9p1, 9.2p1): no hello in 3 s means a stuck master, whose socket is removed (its expanded path from `ssh -G`, only when it is this configuration's socket in the checked directory), and the call runs on its own connection with `ControlPath none`; ssh's own `muxclient: master hello exchange failed` line (ending `\r\n`) in a call's stderr (9.6+) removes it too; a stuck master that later resumes and exits removes its path, by then its successor's socket (one more master is started; apvm cannot identify the stuck master's process to end it first). `control_dir` created `0700` and used only when it is this user's, not a link, not group- or other-writable, every ancestor (links resolved) this user's or root's and not writable by others unless sticky (stricter than OpenSSH: a `0775` home turns it off), and holds a socket and a hard link to it (a test bind and link: the master links its socket into place). A caller may opt in to `/tmp/apvm-mux-<uid>` (sticky root `/tmp`, same checks) when its `control_dir` is too long. `<tag>`: 8 base32 characters of a SHA-256 of the ssh program, the generated file and the destination arguments, so only calls with identical options share a master. Off (never an error, `SshTransport::multiplexing()` says why) without a `control_dir` (the library has no default; the CLI's is `~/.apvm/ssh-mux`), on Windows, with `multiplex: false`, through a proxy, for an unusable directory, or when the expanded socket path exceeds 86 bytes (macOS) / 90 (Linux): `sun_path` minus the NUL and the master's `.<16 random>` bind suffix (one byte more fails the call, verified). Off, the file says `ControlMaster no` and `ControlPath none`, so no connection the user opened with other options is reused.
10. **Concurrency:** `--jobs` (4) globally plus a per-server limit (`ServerLimits`, 4 calls per inventory server, shared by every transport given the same `SshOptions`) below sshd's `MaxSessions 10`.

### 6.2 Probe and identity resolution (read-only)

| Step | Runs as | What (one round trip each) |
|---|---|---|
| H — host | login user | `id -u`, `id -g`, `id -un`, `id -gn`, `id -G`, `printenv SHELL`; `command -v` of sudo, runuser, sha256sum, shasum, openssl and `<wp_cli>` (one statement each); the **walk** of `<path>/wp-content/plugins` (or the pinned `plugins_dir`): one `sh` process `cd -P`s into it one component at a time, then prints `pwd -P` and `stat -c '%u⏎%g⏎%a⏎%F⏎%U⏎%G' .` (names last; `UNKNOWN` = no name), so path and ownership describe the same directory (P4.2 audits: a separate `realpath` and `stat` let the site swap a link between them). A non-link component must land at the expected physical path; a symbolic link is followed only when it and its directory belong to root or the login user and that directory is writable by neither group nor others (release layouts' `current -> releases/<n>`, `/var/www -> /srv/www`); anything else is `plugins_dir_mismatch`. A diagnostic `stat -L` says why a failed walk failed; BSD `stat -f` is retried only when `-c` is refused as an option. On EACCES root `sudo -n -u root -- stat` of the same path (describes a symlink rather than following it, so anything but `directory` is refused), then, immediately before step W, the identity walks the path itself and must find the owner and group root read; `id -u` of the users `run_as` and `owner` name → reference `(U, G, P)`. No generic `sudo -n -l`: the targeted listing runs only after a refusal |
| I — identity | — (pure) | the table below; then a probe of the exact command shape: `<prefix> env -u … WP_CLI_CONFIG_PATH=/dev/null PAGER=cat <wp_cli> --skip-packages --exec='umask(…);' --path=… cli version` (built with `WpCli`) |
| W — WordPress | identity | `wp eval` of a constant snippet (`--skip-plugins --skip-themes`): `WP_CLI_VERSION`, `PHP_VERSION`, WP version, `is_multisite()`, `WP_PLUGIN_DIR`, `WP_CONTENT_DIR`, `siteurl`, `home`, `DISALLOW_FILE_MODS`, the WordPress user (§6.16; with a set `wp_user`, W runs with `--user=<wp_user>`); failures classified |
| O — consistency | identity | `realpath(WP_PLUGIN_DIR)` (from W) must equal the step-H path, else `blocked: plugins_dir_mismatch` until the site pins `plugins_dir`. The identity is never switched to what WordPress reports, because wp-config.php and must-use plugins are under the site's control |
| C — capabilities | identity | `test -w` on the plugins dir and `<content>/upgrade`; `df -Pk` of `remote_tmp_dir` and `WP_CONTENT_DIR`; checksum tool; multisite flag; `siteurl` ≠ `url` → warning |

Identity table (`U:G` = owner:group from step H, or the explicit `owner`, which must then own that dir, else `plugins_dir_mismatch`; `L` = login user, `Lg` = its primary group; "correct at creation" assumes the §6.1 umask):

| `run_as` | Condition | Prefix | Group handling |
|---|---|---|---|
| `auto` | `U == L`, `G == Lg` | none | correct at creation |
| `auto` | `U == L`, `G ≠ Lg` | `sudo -n -u L -g G` if allowed, else none | if no sudo: `chgrp` repair as L when the post-install check finds offenders (needs L ∈ G; none on a setgid tree with umask `0002`, §3.5) |
| `auto` | `U ≠ L`, `U ≠ root` | `sudo -n -u U -g G` (allowed when U ∈ G or a Runas group permits it) | else `sudo -n -u U` + repair |
| `auto` | `U ≠ L`, `L == root`, no sudo | `runuser -u U -g G` | correct at creation |
| `auto` | sudo unusable | — | blocked: `sudo_*` code + exact fix |
| `auto` | `U == root` | — | blocked: `owner_is_root` |
| any | `G` is gid 0 (no `allow_root`) | `sudo -n -u U` without `-g` (P4.2 audit 2; a root login without sudo is blocked: `runuser` needs `-g`) | repaired after |
| `login` | — | none (as L) | owner/group repaired afterwards (needs sudo); removal of foreign-owned files blocked |
| `<user>` | — | as `auto` with `U := <user>` | as `auto` |
| any → root | — | needs `allow_root: true`; adds `--allow-root` | — |

sudo classification (§3.5). It runs when the exact-shape probe fails. With `-n`, sudo prints "a password is required" for every refusal except requiretty, so the stderr of the failed command alone cannot tell the cases apart:

| Signal | Code |
|---|---|
| `sudo: sorry, you must have a tty to run sudo` | `sudo_requiretty` |
| `sudo -n -l -u U -g G true` exits 1 with no output (the user has password-less rules, but not this one) | `sudo_not_allowed` (the fix names the missing Runas rule) |
| `sudo -n -l -u U -g G true` succeeds, but the probe still says "a password is required" (the rule needs a password; `listpw=any` lists it anyway) | `sudo_password_required` (the fix: add `NOPASSWD` to that rule) |
| `sudo -n -l -u U -g G true` succeeds and the probe is refused otherwise (a command-restricted rule) | `sudo_not_allowed` (the fix: identity rules need `NOPASSWD: ALL`) |
| `sudo -n -l …` prints "a password is required" (no password-less rule; "not in sudoers" looks the same) | `sudo_password_required` |
| `command -v sudo` empty | `sudo_missing` |

Every refused probe is logged by sudo (syslog/journald; a file in the harness, §3.5). apvm probes each site once per run and never retries a refused sudo.

Recommended sudoers (documented). Identity rules must be `NOPASSWD: ALL` for the identity user: apvm runs `env` and the WP-CLI argv there (and the probe's constant directory walk, `env … sh -c '<constant>' sh <params…>`), never a shell that parses data. Root is optional:

```
deploy ALL=(www-data) NOPASSWD: ALL               # sites owned by www-data
deploy ALL=(ftpuser : www-data) NOPASSWD: ALL     # FTP-owned sites; plain (ftpuser) suffices if ftpuser ∈ www-data
deploy ALL=(root) NOPASSWD: /usr/bin/stat         # probe fallback when the login user cannot reach a site
```

### 6.3 Planner — pure state machine

Inputs: operation, selection, observed rows (+ detected variants), facts, packages, `PluginHints`, options. Output: `SitePlan { items, warnings }`.

| Op ↓ / observed → | absent | inactive | active | active-network | must-use / dropin |
|---|---|---|---|---|---|
| `activate` | blocked | [Switch] Activate → verify → health | no-op | no-op | blocked |
| `deactivate` | skipped | no-op | Deactivate → verify | Deactivate `--network` → verify | blocked |
| `uninstall` | skipped | Own → Uninstall → verify absent | P1 Deactivate · P2 Own → Uninstall | same, `--network` | blocked |
| `reset` | blocked | Uninstall `--skip-delete` → verify inactive [→ Activate] | P1 Deactivate · P2 Uninstall `--skip-delete` [→ Activate] | same | blocked |
| `delete` | skipped | Own → Delete → verify absent | P1 Deactivate · P2 Own → Delete | same | blocked |
| `ownership` | skipped | Check [→ Repair → Check] | same | same | blocked |

`Own` = owner/group check + repair before removal (§6.8). `[Switch]` = deactivate an active sibling first (§6.9); skipped with `--keep-siblings`. Install policies: §6.7.

Ordering within a site:
1. All pass-1 deactivations (switches included), in reverse dependency order. **Exception:** when the activation is not its item's first step (install, reinstall, `reset --activate`), the switch runs right before it, so a failed install or removal leaves the sibling active, and a sibling sharing data stays loaded during the item's own uninstall (data kept, as without `--activate`); an item's own deactivation stays in pass 1.
2. All pass-2 removals.
3. Installs.
4. Activations, in `Requires Plugins` topological order (a cycle is an error).

Rules:
- **Family rules:** §6.9.
- **Failure propagation:** a failed step stops its item. A failed pass-1 deactivation also blocks the pass-2 steps of family members **in the same batch** that run an uninstall routine (uninstall, reset, reinstall), because the confirmed plan assumed it inactive; a `delete` runs no routine and is never blocked by a sibling. Unrelated items continue, and a sibling is never blocked on its own.
- **Flags:** `--network` is derived from the observed status. Multisite mutations stay blocked until P10.
- **Typestate:** `BatchPlan<Unbound>` → `bind(packages)` → `BatchPlan<Bound>`; only `Bound` can be applied (compile-time).

### 6.4 Executor and verification

- **One step = one remote command + one predicate**, checked by re-reading state:
  - `StatusIs`/`Absent`/`PresentInactive`/`Version` via `wp plugin list --format=json --fields=name,status,version,file,title --skip-update-check --skip-plugins --skip-themes`.
  - `Owned` via `find` (§6.8).
  - `Boots` via `wp option get siteurl` with plugins loaded. Any non-zero exit fails it. WordPress's default fatal handler gives exit 1 with `Error: There has been a critical error on this website.` (§3.5). The message is shown, never relied on: a `fatal-error-handler.php` drop-in or `WP_DISABLE_FATAL_ERROR_HANDLER` changes it.
- **Drift:** the read verifying step *i* is also step *i+1*'s precondition; a mismatch with the plan → `state_drifted`.
- **State decides the outcome:** the expected state → `done`, with a warning when the exit code was non-zero or stderr had `^Error:`; an unexpected state → `failed`, whatever the exit code. The re-read confirms a step when it no longer shows the precondition, or when the state found before the command was not the expected one (a replace that changed the version: `done`, a non-zero exit kept as a warning). Otherwise (reset: inactive → inactive; a replace over the same file and version) it cannot: a non-zero exit or `^Error:` → `failed` (`wp_command_failed`), a lost one → `unknown`; the message says "as before the command" only when the re-read equals what was found.
- **WordPress user:** every step that activates, deactivates, installs, uninstalls or deletes runs with `--user=<ID>` from the probe (§6.16); with none resolved (`wp_user_missing`), those items are `blocked` before anything runs. Verification reads never set a user.
- **Files changed:** each site's report says whether a file-changing step ran (`files_changed`: install, replace, reinstall, uninstall, reset, delete). The CLI then prints once per run: `Note: if PHP-FPM on these servers runs OPcache without timestamp checks (opcache.validate_timestamps=0), reload PHP-FPM to serve the new plugin code.` (D24).
- **Always-run:** lock release and staging cleanup run on every path, **except after an in-flight command** (§6.1 item 7): apvm then sends nothing more to that site in that run, so the site lock is not released (it expires as stale after 30 min, §6.13) and staging is not cleaned up (the 24 h sweep removes it); the site's report says both.
- **Events:** each command, exit code and capped output is emitted as an event; `LogFileReporter` writes the run log.

### 6.5 Two-phase removal

```
Pass 0  read state; block must-use/dropin; family notes (§6.9)
Pass 1  each active target (and each sibling being switched off): wp plugin deactivate <slug> [--network]  → verify inactive
        failure ⇒ that item failed; family members' uninstall/reset in this batch stop (failed, their own
        deactivation done and listed in steps_done; blocked if nothing of them ran); nothing destructive ran for them
Pass 2  each target: [Own] → wp plugin uninstall <slug> [--skip-delete] | wp plugin delete <slug>  → verify
```

The uninstall process boots WordPress with only the still-active plugins, so guards like `class_exists(\BackWPup::class)` let cleanup run. `--deactivate`/`--uninstall` do both in **one** process that already loaded the plugin, so the guard skips cleanup.

### 6.6 Staging (the upload step)

Every package is uploaded before WordPress sees it. Lifecycle per site run:

```
Created ──► Uploading(package-n) ──► Verified(package-n) ──► … ──► Consumed by `wp plugin install` ──► Removed
   │ space check fails ⇒ insufficient_space        │ checksum mismatch ⇒ upload_corrupted
   └──────────────────────── any failure / success ─┴──► Removed (always; failure = warning)
```

| Aspect | Design |
|---|---|
| Where | `<remote_tmp_dir>/apvm.XXXXXXXXXX` (default `/tmp`), created by `mktemp -d` **as the identity**, so it is owned by U:G with mode `0700`, readable by WP-CLI running as the same identity and by nobody else |
| Safe tmp dir (P8.1 audit) | Before the sweep and `mktemp`, one constant `sh` (as the identity, positional data; it first refuses to run as another uid than the identity's) walks `remote_tmp_dir` from `/` like the probe's walk: every directory entered must be owned by root or the identity and, unless sticky, writable by neither group nor others; every link owned by root or the identity, its target checked the same way (`ls -ldn`, mode bits only: POSIX/NFSv4 or macOS `chmod +a` ACLs are not seen, §10). Root and the identity are one trust domain: anything running as the identity can already write the staging dir and the plugin files, so identity-owned ancestors are accepted and only other accounts are kept out. Else `staging_failed`, nothing created: another account could rename the private dir and put its own in place, then read or replace the zip. Not `invalid_input`: the value is valid, the server's state is not |
| Why not `wp-content/upgrade` | WordPress empties `upgrade/` on every extraction, and an interrupted run would leave junk inside the site |
| Names | `package-1.zip`, `package-2.zip`, … Fixed names keep user filenames out of remote commands; WordPress names its working dir after the basename, while the slug comes from the zip root (validated locally) |
| Upload | The local file is streamed over the SSH channel's stdin into `tee -- <dir>/package-n.zip >/dev/null`, run as the identity (upload mode, §6.1). No scp/sftp needed; it rides the multiplexed connection |
| Integrity | Remote SHA-256 (`sha256sum` \| `shasum -a 256` \| `openssl dgst -sha256`) must equal the local one. The tool runs by the absolute path step H found (`env <path> …`), so the identity's `PATH`/`secure_path` cannot change it; a found tool that is not an absolute path, or that then fails to run, is `staging_failed` (fail closed). Only when step H found no tool: size equality + a warning |
| Space | `df -Pk`: free tmp ≥ zip size; free `WP_CONTENT_DIR` ≥ 2 × uncompressed size (extract + copy fallback), else `insufficient_space` before uploading |
| Data flow | local zip → staging → `wp plugin install <staging>/package-n.zip` → WordPress unzips into `wp-content/upgrade/package-n/` → moves to `wp-content/plugins/<slug>/` |
| Cleanup | `rm -rf -- <dir>` as the identity, only if `<dir>` matches `^<remote_tmp_dir>/apvm\.[A-Za-z0-9]{10}$` and was created by this run. A dropped or cancelled run, or a create that fails after `mktemp` ran (output cut, connection lost), leaves the dir to the 24 h sweep |
| Stale sweep | On creation: remove `apvm.*` dirs in `remote_tmp_dir` owned by the identity and older than 24 h (left by killed runs), by exact name pattern. Runs only where the identity cannot rename another account's entry: `remote_tmp_dir` owned by root (a sticky `/tmp`: `rename` fails unless the identity owns the entry) or writable by neither group nor others; in an identity-owned dir others may write (even sticky) it is skipped with a warning (`SweepSkipped`). Each match whose numeric owner (`ls -ldn`; busybox `find` has no `-uid`, `-user N` reads a user named N first) is the identity's is `mv`ed into the sweep's own quarantine `apvm-q.XXXXXXXXXX` (outside the staging glob), re-checked there and only then `rm -rf`ed (check-then-`rm` of a name races, re-audits); anything else goes back with `mv -T` (never through a link or into a dir at the name; BSD `mv` has no `-T`, so it stays) or stays, with a warning. Quarantines are never removed whole: a crashed sweep's old `apvm-q.*` is drained from inside (entered with `cd -P` only if `pwd -P` is `<tmp>/<name>` and `.` is still the identity's, so a link swapped in for it is never followed), its children processed the same way as `./<name>` (never nested), then, back in `<tmp>`, each quarantine is `rmdir`ed; a non-empty one stays, with a warning. Vanished entries are skipped silently |
| Scope | One staging dir per site run, holding all of that site's packages; per-server reuse is enhancement E3 |

### 6.7 Install pipeline

```
sources: --zip FILE            → inspect locally (§6.10)        → Ready(PluginPackage)
         PLUGIN GIT_REF --variants → declared slug(s) (hints)   → Pending{slug, variant}
plan (preflight per site) → confirm → bind (build once into a private temp dir; inspect; slug == declared)
per site (lock held), per package, sequential:
  Stage (§6.6) → policy steps (below) → Install `wp plugin install <staged> [--force]` (never --activate)
  → Verify (row present, file == <slug>/<main.php>, version == header) → Own (§6.8)
  → [Switch (§6.9)] → Activate (if --activate, or it was active before a reinstall) → verify → Boots
  → Cleanup (§6.6)
```

| `--if-installed` | absent | installed, inactive | installed, active |
|---|---|---|---|
| `fail` (default) | install | blocked | blocked |
| `skip` | install | skipped | skipped |
| `replace` / `--force` | install | `install --force` (files replaced, data kept) | `install --force`, stays active (no activation hook, like an update) |
| `reinstall` | install | Uninstall → install | Deactivate → Uninstall → install → Activate |

`Requires PHP` / `Requires at least` above the site's (WordPress's own checks) blocks the item under every policy (`requirements_unmet`, P8.2: WordPress refuses the package, and a reinstall would remove the plugin and its data first); builds are checked at bind. Plan warnings: the same package given twice (installed once); replacing one variant with another (§6.9). Different sources of one slug are `variant_conflict` (§6.9). A `replace` whose site already had the package's main file and version is done with a warning (`ReplaceUnconfirmed`: the re-read cannot confirm it, §9).

`DISALLOW_FILE_MODS` (read in probe step W): WP-CLI ignores it (§3.5), so apvm honors the site's policy itself. Install, reinstall, uninstall, **reset** and delete are `blocked` with `file_mods_disallowed` unless `--allow-file-mods` is given (rev 15: `reset` deletes the plugin's translation files), at plan time and again on the apply's fresh probe, before anything is staged or run (P8.2). Activate and deactivate change no files and proceed.

### 6.8 Ownership, group and group access

- **Reference** `R = (U, G, P)`: owner, group and mode of `WP_PLUGIN_DIR` (`owner: auto`), or an explicit `user[:group]` with `P` still taken from the plugins dir.
- **Expected** for every entry under the target `<plugins_dir>/<slug>` (or `<plugins_dir>/<file>` for single-file plugins):
  - owner U and group G;
  - dirs carry the group r/w/x bits `P` grants, plus setgid when `P` has it;
  - files carry the group r/w bits `P` grants.
  - Bits are only ever added; "other" bits are never touched; `o+w` entries are reported.
- **Check** (one script, as the identity, numeric ids; each listing is the constant `sh -c` `LIST` with its data as positional parameters, running `find T <tests> -print | sed -n -e 1,20p -e '$='`: the first 20 offenders, then their count; `sed` reads to the end, so `find` never meets a closed pipe and its own status is kept through an fd):
  - owner: `! -uid <uid>` (`-uid`/`-gid`: `-user 1001` matches a user *named* 1001 first);
  - group: `-uid <uid> ! -gid <gid>` (only entries of the right owner, so the two listings do not overlap);
  - dirs: `-type d ! -perm -<dir bits>`; files: `-type f ! -perm -<file bits>`;
  - open: `-perm -0002 ! -type l` (reported only).
  - `find`'s own exit status and stderr are kept: an unreadable subtree counts as an offender, never as clean.
  - Before the owner and group listings, `find /dev/null` must work (else exit 70: an error, never skipped) and `find /dev/null -uid 0 -gid 0` must too (else exit 65: no `-uid`, busybox 1.37 verified). A check before a removal whose owner listing is unsupported and whose group listing is clean or unsupported is skipped with a warning (`ItemWarning::OwnershipUnsupported`; the removal is safe without it); every other check fails closed, with no administrator commands (nothing is known to fix) and the advice to install GNU findutils and coreutils.
- **When:**
  - after install/replace/reinstall: full check;
  - before uninstall/delete/reinstall: owner/group only, since a foreign-owned tree cannot be deleted by the identity;
  - `apvm wp ownership`: on demand.
- **Repair ladder** (each rung re-checked, stop when clean):

| Rung | When | Command | Privilege |
|---|---|---|---|
| 1 | Only the group differs and the identity owns the files and is in G (or runs with egid G) | `chgrp -R -h -- +<gid> T` | none |
| 2 | Group bits missing | `find T -type d -exec chmod g+<bits>[s] {} +` and `find T -type f -exec chmod g+<bits> {} +` (symlinks excluded by `-type`, which holds only while nobody else writes there; as the identity this needs no right WP-CLI does not already have) | none (the identity owns T) |
| — | Still mismatched (a foreign owner always is) | `ownership_unfixable`: `failed`, or `blocked` before a removal that nothing of the item reached; the entries, and the commands an administrator can review and run; the plugin stays installed | — |

- **No root repair (P6.3 audit):** apvm never runs `chown` (or anything else that changes files) as root, and a root identity (`allow_root`) never runs rungs 1–2 either: it gets the administrator commands. Root's `chown -R`, `chgrp -R` and `find -exec chmod` check and change entries by name, one at a time; the site's own code can rename inside a group-writable `plugins/`/`wp-content/` between the two and have root change files outside the plugin, and no precondition (root `stat`, a links check, `protected_hardlinks`) is atomic with the change (§3.5). Only an administrator can rule that out.
- **Administrator commands** (`OwnershipReport::commands`, typed and quoted, numeric ids, no prefix; each safe to copy as is, joined with `&&` in the `ownership_unfixable` message), with the precaution: run them as root on the plugins directory, its parents and the plugin only while no process of another account can write there: stop PHP-FPM or the web server, cron/WP-Cron, and FTP/SFTP sessions of the site's users:
  - foreign owner (or an owner listing that failed): one gated command, `l=$(find T ! -type d -links +1 -print) && test -z "$l" && chown -R -P -h -- +<uid>:+<gid> T` (the `chown` runs only when `find` worked and found no multi-linked file, which it would change everywhere; it sets the group too);
  - else group only: `chgrp -R -h -- +<gid> T`;
  - then the rung-2 `chmod`s for the kinds missing bits;
  - none when the server's `find` cannot check (busybox).
- **Guards:**
  - `<plugins_dir>` is the step-H `realpath` (or the pinned `plugins_dir`), and `<slug>` is allowlisted, so the target is always a direct child, never the plugins dir or `/`.
  - Root never deletes or changes anything.
- **At creation:** every WP-CLI call relaxes the umask's group bits from `P` (§6.1). WordPress then keeps the group bits and setgid itself, and rungs 1 and 2 are the safety net. P0 measured both cases: umask `0022` loses setgid, and the ladder repairs it without root.
- **Policies** (`ownership`, per site):
  - `mirror` (default): check, plus rungs 1 and 2; zero root.
  - `mirror-root`: deprecated (P6.3 audit), acts as `mirror`; still accepted so existing inventories load, but not listed among valid values (CLI help, parse errors); `site add/edit/show` warn about it and its `ownership_unfixable` message says it acts as `mirror`. Refusing it would make every command on an inventory holding it fail to load the file, for no safety gain.
  - `check`: report only.
  - `off`: skip everything.

### 6.9 Variants and plugin families

```
Family "backwpup"
  slug backwpup       ← variant free
  slug backwpup-pro   ← variant pro-de  marker inc/Pro/License/License.php contains "https://backwpup.de/"
                      ← variant pro-en  marker inc/Pro/License/License.php contains "https://backwpup.com/"
  conflicts when active together: yes  (shared main-file guard: only one runs per request)
  shared data: yes                     (each uninstall routine cleans data both use)
```

**Principle:** free and pro are **independent plugins**. apvm never blocks installing, activating, uninstalling, resetting or deleting one because of the other; QA can keep both installed or both active to check for errors. apvm only:
1. refuses what is physically impossible (two variants of one slug);
2. picks a safe default when activating next to an active sibling (switch), with an opt-out;
3. states in the plan what BackWPup's own guards will do.

**Where the knowledge lives:**
1. Builders (core) declare the slug per variant, marker files, `conflicts_when_active` and `shared_data`.
2. `ProjectRegistry::plugin_hints()` turns them into `apvm_sites::PluginHints`.
3. That is passed to `SiteManager`. `apvm-sites` holds no plugin-specific code, so a future multi-variant project only needs its builder.

**Rules:**

| Situation | Behavior |
|---|---|
| `install backwpup <ref>` without `--variants` | Input error listing `free, pro-de, pro-en` (the builder default holds two plugins; no silent choice) |
| `--variants free,pro-en` | Both built in one build and installed side by side (`backwpup`, `backwpup-pro`) |
| `--variants pro-de,pro-en` | `variant_conflict`: both install to `backwpup-pro` |
| pro-de on the site, pro-en requested | A replacement: `--if-installed` applies (`--force` is fine); plan: "replace pro-de 5.7.6 → pro-en 5.7.7" |
| Activate pro while free is active (default) | **Switch:** deactivate free (own process, verified) → activate pro (own process, verified) → boot check; confirmation needed. The boot check is pro's first request as the loaded edition, so its install routine runs there when the stored version differs (§3.1) |
| Activate pro while free is active, `--keep-siblings` | Plain activation in its own process; both end up active. Plan note: only one edition runs per request. That is pro, which loads first. Its install routine runs only if its version differs from the one free stored, so pro-only setup may not happen next to a free of the same version, exactly as from the dashboard. The boot check still runs |
| Activate free and pro in one command | Needs `--keep-siblings` (else `variant_conflict`) when at least one is activated on request; activated in the given order. Items that will activate count, and so do targets already active that stay so (an `activate` no-op; with `install --activate`, an active plugin replaced, or skipped / refused by `--if-installed skip|fail`): `activate --project backwpup` or `install free,pro-en --activate` with free active and pro not is `variant_conflict`, never a silent switch of free; other skipped and blocked items do not count; siblings that were both active and are restored or stay so (reinstall, `reset --activate`, `activate` of both active) do not conflict |
| `reset --activate` of an inactive pro while free is active | Switch, right before pro's activation (after the reset, so free's presence keeps the shared data, as a plain `reset` does); both stay active with `--keep-siblings`. An active pro is restored, never switches. Resetting both with `--activate` when either was inactive needs `--keep-siblings` (else `variant_conflict`) |
| Switch done, then the activation or its boot check fails | No rollback: the sibling stays off and the target is not active (re-activating could hit the same fatal). The report says the sibling was switched off and not restored |
| An active sibling's state cannot be read (e.g. hidden by a must-use plugin) | The switching item is `blocked` (`undetermined`) until `REGULAR_PLUGINS` is read: never guessed |
| `install … --activate` with free + pro, or pro next to an active free | Same two rules: switch by default, both with `--keep-siblings` |
| Uninstall / reset pro while free's state cannot be read | Allowed. Plan note: whether the shared data is kept is unknown (never implied either way); `REGULAR_PLUGINS` is read when a must-use plugin or drop-in may hide free |
| Uninstall / reset pro while free is **active** | Allowed. Two-phase for pro itself. Plan note: BackWPup's uninstall guard sees free loaded and keeps the shared data (intended by BackWPup) |
| Uninstall / reset pro while free is installed but **inactive** | Allowed. Plan note: the data shared with free is removed |
| Uninstall both, one or both active | Pass 1 deactivates every active target, pass 2 uninstalls: both cleanups run |
| Failed deactivation of free while uninstalling both | Pro's pass 2 in **that batch** is blocked: the confirmed plan assumed free inactive. Running pro's uninstall alone afterwards is never blocked |
| `deactivate`, `delete` | Never touch or depend on siblings (`wp plugin delete` runs no uninstall routine, so deleting both never guards one by the other) |
| `--project backwpup` | Every installed member on each site |
| `list` / `status` | Variant shown (`backwpup-pro  BackWPup Pro (pro-en)`); marker not found → `pro-?` (covered by a core test) |
| Any zip | The same markers are checked inside the zip, so a manually downloaded BackWPup zip gets the same rules |

**Detection on a site:** for each installed family slug with marked variants, one script (as the identity) runs `grep -F -q -- '<needle>' '<plugins_dir>/<slug>/<marker path>'` per variant (regular files only) and prints the match. Marker paths are allowlisted relative paths. Only "found" and "absent" are answers: a check that cannot tell (unreadable or irregular file, refused sudo) makes the variant `pro-?` with a warning.

### 6.10 Package inspection (local)

| Rule | Detail |
|---|---|
| File | Regular file named `*.zip`, ≤ 256 MiB, read into memory once (hash and inspection see the same bytes; nothing is extracted) |
| Directory | One reading for libzip, PclZip and the zip crate (revision 10): exactly one end record in the last 64 KiB, its comment ending the file; a central directory ending at it with exactly the declared records; consistent ZIP64 records; no multi-disk archive; no renaming Unicode path field; no DOS folder attribute on a file; no duplicate names → else `Ambiguous` / `DuplicateEntry` |
| Bomb limits | ≤ 100 000 entries (from the end record, before entries are parsed); declared uncompressed total ≤ 1 GiB; every entry decompressed with its exact declared size and CRC-32; total reads ≤ 4× file size + 1 MiB |
| Compression | Stored or Deflated only; encrypted entries refused |
| Paths | apvm's own rules (zip 8.6's `enclosed_name()` accepts absolute paths): no `..`, `.` or empty component, no leading `/`, no NUL, no backslash; also checked under `__MACOSX/`; symlink entries warned |
| Structure | Exactly one top-level dir (ignoring `__MACOSX/` only: a top-level `.DS_Store` or any other file is refused, since WordPress counts hidden files); its name passes the slug allowlist |
| Plugin | A `<root>/*.php` with `Plugin Name:` in its first 8 KiB; main = `<root>/<root>.php` if headered, else the first headered (sorted); several → warning |
| Headers | WordPress 7.1.3 `get_file_data`/`get_plugin_data` semantics on bytes (short `<?` tags, `''`/`'0'` empty, `Network` falling back to `Site Wide Only`, `Requires Plugins` cleanup): Name, Version, Requires at least, Requires PHP, Network, Requires Plugins, Text Domain. Names are decoded as libzip does (UTF-8 guessed without the flag). Note: WordPress's own `check_package()` reads requirements from the first headered file in `glob` order, which can differ from the main file when several are headered (already a warning) |
| Variant | `PluginHints` markers searched while streaming each entry: exactly one match → that variant; a single-variant slug without marker → that variant; none → `Undetermined`; several → `Undetermined` + warning |
| Identity | SHA-256 + size |

### 6.11 Multisite (P10)

- **Activation:** network-only plugins (`Network: true`, from the package or a constant headers snippet) are activated with `--network`; `--network` on a single site is an input error.
- **Before destructive steps:** a constant snippet lists per-subsite activations: every row of the `blogs` table with its routed URL (`domain` + `path`, `siteurl`'s scheme; never `home`) and its `active_plugins`, read with `$wpdb` from that site's own options table (one query per site, no `switch_to_blog`/object cache); a failed query ends the read with `Error:` (exit 1), never an empty list. Pass 1 also deactivates on each subsite (`--url=<subsite>`, only when that URL loads that site), verified by re-running the snippet with the same `--url`.

### 6.12 `apvm wp run` — WP-CLI passthrough

| Aspect | Design |
|---|---|
| Execution | The arguments become `wp` argv elements, quoted, in a stdin-delivered script: no shell interpretation of `; \| & $() * ~`, any byte but NUL allowed. Runs as the site identity (owner:group), hermetic and with the umask relaxation (§6.1), with apvm's `--path`, the site's `--url` and the site's WordPress user (`--user=<ID>`, §6.16) unless the arguments carry their own `--user=…`, or `wp_user` is `false`. No user resolved: the command runs without one, with a warning (reads must not need an admin). With a user, content commands follow `kses` as in the dashboard (§3.6) |
| Allowed overrides | `--url=…` (subsite targeting; must be a valid site URL), `--skip-plugins[=…]`, `--skip-themes[=…]`, `--user=…` (WP user), `--format=…` (not a global), `--debug[=…]`, `--quiet` |
| Refused params | Every WP-CLI global parameter except the allowed overrides. Notably: `--exec` and `--require` (they run arbitrary PHP and would bypass the classification); `--path` (apvm owns it); `--ssh` and `--http` (would hop elsewhere); `--allow-root` (identity policy); `--prompt` (interactive); `--skip-packages` and `--context` (apvm sets them); `--blog`, `--color`; the bare and `--no-…` forms of every global (`--no-skip-packages` would undo apvm's own); a leading `@alias`. WP-CLI matches names exactly (`--req=`, `--REQUIRE=` are not globals), anywhere in the arguments, after `--` too. Enforced by `WpCli::arg` (`allowlist::wp_cli_arg`) for every caller, not only `wp run` |
| Refused commands | `shell`, `db cli` (interactive); `server` (long-running); `cli update`, `package …` (WP-CLI itself, not the site); `plugin uninstall … --deactivate` and `plugin deactivate … --uninstall` (break two-phase removal: the error points to `apvm wp uninstall`) |
| Classification | `read-only` = allowlisted command paths (e.g. `plugin list/get/status/is-installed/is-active/path`, `theme list/get/status`, `option get/list/pluck`, `core version/is-installed/check-update/verify-checksums`, `config get/list/has`, `user list/get`, `post list/get`, `post meta get/list`, `term list/get`, `comment list/get/count`, `site list`, `cron event list`, `cron schedule list`, `db size/tables`, `transient get`, `rewrite list`, `role list`, `language core/plugin/theme list`, `cli version/info`, `help`; `search-replace … --dry-run` without `--export` or `--log`, which write files even then, §3.5). Everything else, including `eval`, is `may-write` |
| Confirmation | `may-write` → plan + confirmation (CLI) / `allowWrites: true` (NAPI). The site lock is held for every `wp run`, read-only ones included: they load plugins, which may write. Every target is probed first and sites of one install are checked as for lifecycle work (§6.13 same install: a shared lock path serializes them with a warning; different lock paths fail those sites, `invalid_input`). A lost or timed-out call leaves the lock in flight, read-only or not (the remote guard may still be ending it) |
| Timeout | `--timeout`, else the site's `command_timeout_secs`, at most 1500 s (25 min) so a call plus the guard's 5 s ends before the lock is stale (30 min): a longer `--timeout` is refused; a longer site setting is clamped with a warning (refusing would block reads on sites whose long timeout is meant for installs) |
| Output | One target: raw stdout/stderr, apvm exits with WP-CLI's status (255 arrives as 254), or 255 when apvm could not run the command (scripting: `apvm wp run -s shop -- plugin is-active x && …`). Several targets: a header block per site (or `--json` with `{site, exit, stdout, stderr, truncated}`); exit 0 only if all succeeded |
| Scope | One WP-CLI command per invocation; arguments are taken verbatim, so `run -- plugin delete x` really deletes (documented: use the dedicated verbs for safe lifecycle work) |
| Nature | The classifier is a guard against mistakes, not a sandbox: `eval` runs arbitrary PHP as the identity by design |

### 6.13 Site lock

- **Lock:** `mkdir <remote_tmp_dir>/apvm-lock-<first 16 hex of SHA-256(path)>` (atomic on POSIX), as the identity, holding a `holder` file: local `user@host`, pid, operation, start time (RFC 3339).
- **Held** for every mutating operation (install, activate, deactivate, uninstall, reset, delete, `ownership --fix`) and every `wp run`. apvm's own reads (`list`, `status`, probes) never lock: they skip plugins.
- **Busy:** wait up to `--lock-wait` (60 s) while printing the holder, then `site_locked`.
- **Stale:** a lock not taken or refreshed for 30 min is removed with a warning (only if, once moved aside, it still has the token read and is still stale: a fresh lock is put back, never over one made meanwhile); a lock owned by a different user (sticky `/tmp`) is reported instead.
- **Heartbeat:** the holder refreshes the lock (`touch`, then owner and token re-checked) when 2 min passed since it was taken or last refreshed, checked when each step starts, between a read's `plugin list` and `REGULAR_PLUGINS`, before its command and before its verifying re-read (so the age stays under 2 min + one remote call: a command, or one site read with its retries; a loss during a read is caught before any command); a lock gone, another holder's, or not refreshable stops the site's remaining items (`site_locked`).
- **Release** on every exit path but one: after an in-flight command it is left to expire as stale (§6.4 Always-run; for `wp run`, after any lost or timed-out call, read-only included); the path is validated before `rm -rf`.
- **Manual:** `apvm site unlock <ID>` shows the holder and removes a stuck lock (as the identity) after confirmation.

### 6.14 Recovery

- **Activation breaks the site:** `health_check_failed`, and the output prints `apvm wp deactivate <slug> -s <site> --no-load`. That command runs `--skip-plugins=<slug>`, so the deactivation hook does not run, which the output also says.
- **Reads survive a broken plugin:** they use `--skip-plugins --skip-themes`, so a regular plugin that breaks the site does not stop them.
- **They do not survive a broken must-use plugin or drop-in:** those still load under `--skip-plugins` (§3.5), so a fatal there fails every WP-CLI command.
  - `status` then reports `undetermined` and mutations `wp_command_failed`, with the error excerpt.
  - apvm cannot repair this: it never touches must-use plugins or drop-ins.

### 6.15 Status queries (`status`, `is-installed`, `is-active`)

- **Read-only:** never locks, never mutates; transport failures are retried like any read.
- **One read per site:** probe (identity) → `wp plugin list` → marker checks only when `--variant` is given or a family slug is shown → ownership check only with `--ownership`.
- **Rows:** one per site × requested plugin, **absent ones included** (unlike `list`); `--project`/`--all` expand per site. `--project` with nothing installed: every project slug `absent` (an empty selection never meets an expectation). `--all` with an assertion: each plugin it cannot select (unknown status, unnameable, non-UTF-8 file) is an undetermined row (plugin `—`/`null`, file shown when known) unless `--exclude` names its WP-CLI name (folder or file without `.php`); a plain query only warns. `--exclude` without `--all` is a clap error naming `--all`.
- **Expectations:**

| `--expect` | Met when the observed status is |
|---|---|
| `installed` | anything but absent |
| `absent` | absent |
| `active` | `active` or `active-network` |
| `active-network` | `active-network` |
| `inactive` | `inactive` |

- `--version` compares the exact version string; `--variant` compares the detected variant (unknown → undetermined).
- **Per row:** met / not met / undetermined. **Exit:** 1 if any row is not met, else 3 if any is undetermined, else 0 (§5.5); a plain query (no expectation) exits 0, or 3 if anything is undetermined; refusals before connecting exit 2 (so 1 means only "not met"). An unreachable site is never reported as "not installed".
- **Output:** a table, `--json` rows `{site, plugin, status, version, variant, file, check, code}`; `is-*` with `--quiet` print nothing, update notice included (for `&&` in scripts).

### 6.16 WordPress user (revision 19)

Which WordPress user WP-CLI acts as (`--user`, global parameter). Facts: §3.6.

| `wp_user` | Step W | Result |
|---|---|---|
| unset (default) | runs without `--user`; the snippet picks the user | the pick, or none (`wp_user_missing`) |
| `"<login\|email\|ID>"` | runs with `--user=<value>`; the snippet checks the current user | that user, or the probe fails with `wp_user_invalid` (unknown: WP-CLI's `Invalid user …` error; or not eligible) |
| `false` | runs without `--user` | none, on purpose (no error) |

- **Eligible:** single site: `WP_User->allcaps` grants `activate_plugins`, `install_plugins` and `delete_plugins` (unmapped, so `DISALLOW_FILE_MODS` does not hide every admin). Multisite: a super admin (`get_super_admins()`). Never `user_can()` (§3.6).
- **Pick (unset):** single site: users whose roles grant all three capabilities (`get_users`: `role__in`, `orderby ID ASC`, `number 100`), the first one whose `allcaps` is eligible (a user's own `false` grant can override the role). Multisite: the lowest-ID super admin (listed logins with no user, or matching one only in another case, are skipped). Users eligible only through their own grants are not picked (set `wp_user`).
- **Snippet:** a constant (§10 T1), so no value reaches it: it prints `wp_user` = `{"current": <id or 0>, "current_login": …, "current_eligible": bool, "pick": <id or null>, "pick_login": …}` inside `SITE_FACTS`. Logins are data, only ever shown: one breaking the rule (≤ 60 characters, no control or invisible character) is dropped and the user shown as `#<ID>`; escaped when shown.
- **Use:** the resolved numeric ID, `--user=<ID>` (§3.6: unambiguous), on activate, deactivate, install, uninstall, reset, delete (§6.4) and `wp run` (§6.12). Never on reads, step I (`cli version`) or the `Boots` health check, which must work for anyone.
- **Shown:** `site test` (`WordPress user: admin (#1, picked)` / `(#7, wp_user)` / `none (wp_user: false)` / warning `wp_user_missing`), the confirmation plan header, `--json` (`"wp_user": {"id", "login", "source": "picked"|"configured"} | null`).
- **Fresh every run:** the probe runs per operation (`Session::open`), so a deleted or demoted admin is never reused, and apvm never writes the pick to the inventory.
- **`wp_user_missing`** blocks only lifecycle items (fix: `apvm site edit <ID> --wp-user <LOGIN>`, or `--no-wp-user`); `wp run` then runs without a user, with a warning (§6.12); `site test` reports it as a warning, since reads work.

---

## 7. Data model — `~/.apvm/inventory.json`

```json
{
  "version": 1,
  "defaults": {
    "ssh": { "user": "deploy", "port": 22, "identity_file": "~/.ssh/id_ed25519",
             "connect_timeout_secs": 15, "multiplex": true }
  },
  "servers": [
    { "id": "eu-1", "name": "EU VPS", "host": "203.0.113.10",
      "ssh": { "user": "ubuntu", "identity_file": "~/.ssh/eu1_ed25519" } },
    { "id": "staging-box", "host": "staging" }
  ],
  "sites": [
    { "id": "shop", "server": "eu-1", "path": "/var/www/shop/public", "url": "https://shop.example.com" },
    { "id": "ftpsite", "server": "eu-1", "path": "/home/ftpuser/public_html", "notes": "ftpuser:www-data" },
    { "id": "blog", "server": "eu-1", "path": "/var/www/blog",
      "wp_cli": ["/usr/bin/php8.3", "/opt/wp-cli.phar"], "run_as": "login", "ownership": "check" }
  ],
  "groups": [ { "id": "qa", "sites": ["shop", "ftpsite", "blog"] } ]
}
```

`"host": "staging"` can be an `~/.ssh/config` alias.

| Type | Fields (optional unless **bold**) |
|---|---|
| `SshSettings` (defaults / server) | `user`, `port`, `identity_file`, `connect_timeout_secs`, `known_hosts_file`, `ssh_config_file`, `proxy_jump`, `multiplex`; defaults only: `binary` |
| `Server` | **`id`**, **`host`**, `name`, `ssh`, `notes` |
| `Site` | **`id`**, **`server`**, **`path`**, `url`, `wp_cli` (`["wp"]`), `run_as` (`auto`), `owner` (`auto` = owner:group of the plugins dir, §6.2), `ownership` (`mirror`; `mirror-root` is deprecated and acts as `mirror`), `plugins_dir` (pins a non-standard `WP_PLUGIN_DIR`), `allow_root` (`false`), `remote_tmp_dir` (`/tmp`), `command_timeout_secs`, `wp_user` (unset = picked; a login, email or ID; `false` = none, §6.16), `name`, `notes` |
| `Group` | **`id`**, **`sites`**, `notes` |

| Value | Allowlist | Goes to |
|---|---|---|
| ids | `^[a-z0-9][a-z0-9._-]{0,63}$`, unique per kind | local |
| `host` | `[A-Za-z0-9._:-]`, no leading `-`, ≤ 253 | ssh argv |
| `user`, `run_as`, `owner` parts | `[A-Za-z0-9._-]`, no leading `-`, ≤ 64, not all digits, not `.`/`..`; `root` (any case, user or group) needs `allow_root: true`; `owner` is `auto`, `user` or `user:group`; `auto` and `login` never name a user (`auto:<group>` refused) | ssh argv / remote |
| `port` | 1–65535 | ssh argv |
| `connect_timeout_secs` / `command_timeout_secs` | 1–3600 / 1–86400 | ssh argv / local |
| `proxy_jump` | ≤ 8 comma-separated `[user@]host[:port]` hops, ≤ 1024 bytes, not `none`; a bracketed IPv6 address only in the last hop | ssh argv / ssh's shell |
| `path`, `plugins_dir` | absolute and canonical (no empty, `.` or `..` component, no trailing `/`, not `/`); no backslash, control or invisible formatting character; no whitespace but spaces, and no component starting or ending with a space; ≤ 4096 bytes | remote |
| `remote_tmp_dir` | as `path`, and `^[A-Za-z0-9._/+-]+$` (the `UploadScript` allowlist, §6.1, so the inventory never accepts what an upload would refuse) | remote |
| `url` | `http(s)://host[:port][/path]`: lowercase scheme; a DNS name (labels 1–63 characters, no leading or trailing `-`), an IPv4 address or `[IPv6]`; path `[A-Za-z0-9._~/-]` and `%`-escapes, with no `.` or `..` segment; no user info, query or fragment; ≤ 2048 bytes | remote |
| `wp_cli` | `[program]` (a command name, or an absolute canonical path), or `[PHP interpreter, -n/-q…, absolute WP-CLI script]`, at most 4 tokens; tokens of `[A-Za-z0-9._/+-]`, none starting with `-` except the options (the command follows `env`, §6.1) | remote |
| SSH local paths (`identity_file`, `known_hosts_file`, `ssh_config_file`, `binary`) | `[A-Za-z0-9._/\:+-]`, `~` only as a leading `~/`, no leading `-`, canonical (no empty, `.` or `..` component), ≤ 4096 bytes; `known_hosts_file` is not `none`, `NUL` or `/dev/…`; `binary` only in `defaults.ssh`; `~` expanded and existence checked at use | ssh argv / ssh's shell |
| `wp_user` | a string of 1–100 characters (`user_email` allows 100, `user_login` 60), no control or invisible formatting character, no leading or trailing whitespace, no leading `-`; or `false` (`true` is refused) | remote (`--user=`, quoted) |
| `name` / `notes` | 1–128 / 1–1024 characters, no control or invisible formatting (Unicode Cf, Zl, Zp) character | local |
| slug | `^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$` | remote |
| variant marker path / needle (hints, §6.9) | relative, canonical, ≤ 1024 bytes, `[A-Za-z0-9._-]` components ≤ 255 / printable ASCII, ≤ 256 bytes (it may hold `'` and `\`, so it is always quoted) | remote |

File handling:
- **Load:** a missing file is an empty inventory. Parsing uses `deny_unknown_fields`, requires `version`, accepts records only as JSON objects, reads `null` as unset and ignores a leading UTF-8 BOM. Then full validation runs, reporting every problem with its location (`sites[1].server: unknown server 'eu-2'`). A newer `version` (read from the JSON object) is read-only when this build can read it fully (every field and value known, every rule passed). Otherwise it is refused with `inventory_unsupported`, and its problems stay listable.
- **Save:** lock (`inventory.json.lock`, `std::fs::File::lock`, created `0600`, never removed) → temp file created `0600` with `create_new` → fsync → rename → fsync dir (best effort: once renamed, the save has landed). Missing parents are created `0700`. Edits are read-modify-write under the lock (`io::update`), which writes only when the change succeeds and changes something; `load` takes no lock (a save is one rename).
- **Limits:** documents over 16 MiB are refused on read and write. A newer inventory is never written, even when a change replaces it whole or a forced save targets it (`inventory_read_only` if this build can read it, else `inventory_unsupported`, as `update`). A forced save replaces damaged, older and same-version files (a `version` that is not a whole number up to u32 max counts as damaged; with duplicate `version` keys the last one counts), and refuses a file it cannot read (`inventory_io`), since it cannot rule out a newer one; to restore a backup over a newer or unreadable file, move that file aside by hand first.
- **Refused:** a symlinked path (the file or its lock file, even dangling; the directories above may be links, e.g. macOS's `/tmp`), a directory or special file at either path, and a path that names no file (empty, `/`, `..`, or ending with a separator, `/.` or `/..`) or whose file name ends with `.` or a space (Windows strips those, so two spellings would lock different lock files; refused on every platform). Errors carry the path (`inventory_io`). Writes refuse such targets before taking the lock, so nothing is created; front ends check the path as given (`io::check_path`) before making it absolute.
- **Lock wait:** a busy lock is retried for at most 10 s (`io::LOCK_WAIT`), then the write fails with `inventory_locked` and nothing is written (revision 11).
- **No lost edits (revisions 12, 13):** callers that keep an inventory in memory between load and save use `io::load_tracked` + `io::save_if_unchanged`: under the lock the file must still match the fingerprint of the bytes loaded (or still be missing), else `inventory_changed` and nothing is written (the file is also compared before the lock, so a refusal usually creates nothing). `io::save` (blind overwrite) is only for a deliberate "force". `io::save`, `io::save_if_unchanged` and `io::update_tracked` return the fingerprint of the file afterwards; a caller never reloads just to get one.

---

## 8. Architecture

```
apvm-config   apvm-storage        apvm-sites (NEW: inventory · remote · wp · package · ops · hints) ──► apvm-process (rev 15)
       \         /                  ▲      ▲
        apvm-core ──────────────────┘      │   core uses: PluginHints (from builders), build → package → install
         ▲     ▲                           │
     apvm(cli)  apvm-napi ─────────────────┘   front ends: args, prompts, rendering, default locations
```

```
crates/sites/src/
  lib.rs, error.rs (Error + stable code()), problem.rs (located problems), allowlist/{mod, net, paths}.rs (value rules),
  hints.rs, layout.rs (file/dir *names* only)
  inventory/{mod, model, validate, io, resolve}.rs
  package/{mod, headers, rules, archive, layout}.rs
  remote/{mod, quote, script, statement, identity, transport, capture, local, fake, ssh, classify, mux}.rs, remote/ssh/{config, files}.rs
  wp/{mod, command, parse, state, snippets, probe, classify}.rs
  ops/{model, plan, order, apply, verify, ownership, variants, staging, install, list, status, lock, run, runner, report}.rs
  progress.rs (SiteEvent, SiteReporter, Null/Closure/LogFileReporter) · session.rs · manager.rs
crates/process/src/lib.rs (rev 15: core's former process.rs; command/spawn/output, tree kill, ProcessScope)  ·  crates/core/src/deploy.rs  ·  crates/core/src/build/plugins/*.rs (slugs, markers)  ·  projects/{registry, hints}.rs (plugin_hints)
crates/cli/src/commands/{server, site, group}.rs · commands/wp/{mod, args, render, list, status, install, activate,
  deactivate, uninstall, reset, delete, ownership, run}.rs · prompt.rs
crates/napi/src/{sites_inventory, sites, sites_types, sites_progress}.rs
tests/e2e/sites/…  ·  tests/support/fake-remote/{fake-ssh, fake-sudo, fake-wp}
```

### 8.1 Library contract

1. **Every capability is an `apvm-sites` API.** It covers `Inventory` (+ io), `SiteManager` (`probe`, `list`, `status`, `plan`/`apply`, `run_wp`, `unlock`), `PluginPackage::inspect`, `wp::classify`, `PluginHints`, and the reporters (including `LogFileReporter`).
2. **Front ends add only** argument parsing, confirmation, rendering, and default locations (`~/.apvm` + `layout` names). The env override helper `inventory::io::env_override()` (`APVM_INVENTORY`) lives in the library, mirroring `config_io::cache_dir_env_override`.
   Inventory edits go through `io::update` (CLI), `io::update_tracked` (`SiteInventory.update`) or `io::load_tracked` + `io::save_if_unchanged` (`SiteInventory.load` … `save`); a front end never writes back a whole document blindly unless the user forces it.
3. **Core uses it now** for two things:
   - `ProjectRegistry::plugin_hints()` (family/variant knowledge comes from builders);
   - `Apvm::build_package` + `Apvm::install_build` (plan → build → bind → apply, no prompts), used by NAPI `installBuild` and by any future core feature. The CLI uses the stepwise API so it can confirm before building.
4. **No defaults in libraries**, following the existing rule: inventory path, `control_dir` and log path are always passed in.
5. **Growth-safe API:** events, outcomes, codes and requests are `#[non_exhaustive]`; boxed-future `Transport` trait (dyn-compatible, no `async-trait`).

```rust
pub struct SiteManager { /* Inventory + PluginHints + SessionOptions { control_dir, jobs, per_server, timeouts, lock_wait } */ }
impl SiteManager {
    pub fn new(inventory: Inventory, hints: PluginHints, options: SessionOptions) -> Self;
    pub async fn probe(&self, t: &Targets, r: &dyn SiteReporter) -> ProbeReport;
    pub async fn list(&self, t: &Targets, f: &ListFilter, r: &dyn SiteReporter) -> ListReport;
    pub async fn status(&self, t: &Targets, p: &PluginSelection, e: &Expectations, r: &dyn SiteReporter) -> StatusReport;
    pub async fn unlock(&self, site: &SiteId) -> Result<Option<LockHolder>>;
    pub async fn plan(&self, req: OperationRequest, t: &Targets, r: &dyn SiteReporter) -> Result<BatchPlan<Unbound>>;
    pub async fn apply(&self, plan: BatchPlan<Bound>, r: &dyn SiteReporter) -> Report;
    pub async fn run_wp(&self, t: &Targets, run: WpRun, r: &dyn SiteReporter) -> Result<RunReport>;
}
#[non_exhaustive]
pub enum OperationRequest {
    Install { sources: Vec<PackageSource>, policy: IfInstalled, activate: Option<Activation>, health_check: bool },
    Activate { plugins: PluginSelection, activation: Activation, health_check: bool },
    Deactivate { plugins: PluginSelection, no_load: bool },
    Uninstall { plugins: PluginSelection },
    Reset { plugins: PluginSelection, reactivate: bool, keep_siblings: bool },
    Delete { plugins: PluginSelection },
    Ownership { plugins: PluginSelection, fix: bool },
}
pub struct Activation { pub network: bool, pub keep_siblings: bool }
pub struct Expectations { pub state: Option<ExpectedState>, pub version: Option<String>, pub variant: Option<String>, pub ownership: bool }
pub fn classify(args: &[String]) -> WpClassification; // ReadOnly | MayWrite | Refused(reason)
// core
impl Apvm {
    pub fn plugin_hints(&self) -> Result<PluginHints>;   // fallible: custom builders can declare invalid hints
    pub fn declared_packages(&self, project: &str, variants: &[String]) -> Result<Vec<PackageSource>>;
    pub async fn build_package(&self, req: BuildPackageRequest, r: &dyn ProgressReporter) -> Result<BuiltPackages>;
    pub async fn install_build(&self, sites: &SiteManager, req: InstallBuildRequest,
                               b: &dyn ProgressReporter, s: &dyn SiteReporter) -> Result<Report>;
}
```

---

## 9. Reliability rules

1. **State is the success criterion:** every mutation is followed by a read.
2. **Parsing:** reads parse framed `--format=json`.
   - PHP notices or deprecations before or after the JSON payload are skipped with a warning. Example: WP-CLI 2.12.0 on PHP 8.5 with `display_errors` on prints one before it (§3.5).
   - Unparseable output → `wp_command_failed` with an `escape_debug` excerpt.
   - Notices never read as "not installed".
3. **Matching:** rows match by `name == slug`, cross-checked with `file`.
4. **Reads vs mutations:** reads use `--skip-plugins --skip-themes --skip-update-check`; mutations never skip plugins (except the explicit `--no-load`).
5. **No retries:** mutations are never retried; a transport loss or timeout, or a start not seen → re-read → done/unknown, and a boot check that did not complete → unknown; either way the site's later steps stop (§6.1 item 7).
6. **One process per step:** steps within a site are sequential and the site lock is held. The lifecycle verbs never use WP-CLI's `--all`, `--exclude`, `--deactivate`, `--uninstall` or `install --activate` (a golden test asserts it).
7. **Uploads:** SHA-256 verified; staging and lock always cleaned up.
8. **Partial failures:** never hide successes (each item lists its verified steps, `steps_done`); an item stopped after a step ran is `failed`, never `blocked`; the exit code reflects any failure.

---

## 10. Security model

Threats:

| # | Threat |
|---|---|
| T1 | Untrusted strings from automation (NAPI callers deriving slugs, paths or WP-CLI args from PR titles or webhooks) |
| T2 | A hostile or wrong zip |
| T3 | The sudo/root boundary |
| T4 | Hostile remote output |
| T5 | Secret leakage |
| T6 | MITM |
| T7 | Accidental mass destruction |

| Control | Threats |
|---|---|
| No local shell: argv arrays only | T1 |
| Allowlists in the library (NAPI covered); POSIX quoting; stdin delivery, so the login shell never parses data; `UploadScript` limited to safe values | T1 |
| Lifecycle slugs must be echoed back by `wp plugin list` before any mutation | T1, T7 |
| `wp eval` only with compile-time constant snippets (except `wp run`, where the operator asks for it) | T1 |
| `wp run`: argv-only, every global parameter refused in every form and position except the allowed overrides (no `--exec`/`--require`), refused commands, read-only allowlist, confirmation / `allowWrites`, identity-run, lock | T1, T7 |
| Hermetic WP-CLI: no user config, no packages, code-loading environment variables removed with `env -u` (§6.1); the identity is derived from the plugins dir's `stat`, never from WordPress's own report (§6.2) | T1, T4 |
| Zip rules (§6.10) | T2 |
| Staging only in a `remote_tmp_dir` no other account can change, checked as the identity right before `mktemp` (§6.6); the stale sweep runs only where the identity cannot rename other accounts' entries, and removes only what it moved into its own quarantine and re-checked there, never a quarantine whole; remote SHA-256 by the tool's absolute path | T2 |
| `sudo -n` only; no shell parsing data under sudo or runuser (`env` + the WP-CLI argv; the probe's walk is constant code with positional data); root commands are a closed enum: `stat` only; root never deletes or changes files (no `chown`: racy by name against the site's code, §3.5, §6.8); ownership repairs only as the identity | T3 |
| Remote guard (§6.1 item 7): a call apvm stopped waiting for ends on the server too (channel closed, or its deadline), so no root or identity process outlives it | T3, T7 |
| Nonce framing, output caps, strict parsers, `escape_debug`; `ssh_*` classes only when ssh exits 255 (remote stderr shares the stream) | T4 |
| No stored secrets; inventory and logs `0600`; no secrets in argv | T5 |
| `BatchMode yes`; apvm's known_hosts (the inventory's file, else the user's `~/.ssh/known_hosts`, never one an ssh_config names; a file that keeps nothing refused); `accept-new` only per run; `no` never; all of it in a generated `-F` file, so jump hosts get it too (rev 16) | T6 |
| Plan + one confirmation; non-TTY needs `-y`; `--dry-run`; empty selection = error; site lock | T7 |

**Known limits:**
- The identity comes from the plugins directory's owner as one process sees it at the end of a walk that follows only links the site cannot plant (owned, with their directory, by root or the login user, the directory writable by neither group nor others): the site cannot point the identity at another account's directory, even by swapping links during the probe. For a directory only root's `stat` can read, the identity's own walk must find the same owner and group immediately before WordPress loads. **Residual window:** between that final check and WP-CLI's own load of the site, the site can change the files it owns (wp-config.php, the plugins); that cannot change which identity was chosen, only what the site's own code does as that identity, which it controls anyway.
- The walk follows a link's target component by component (`readlink`, each component checked by the same rules, at most 40 links; audit 3: a trusted link into a directory the site owns could otherwise reach through a link the site planted there).
- Permissions are read from mode bits only (the probe's walk, staging's tmp dir check): NFSv4 or macOS (`chmod +a`) ACLs that let others write a directory holding a trusted link, or grant access the mode does not show, are not seen.
- A sudoers `env_reset`/`env_keep` that drops or sets `LC_*` differently can localise sudo's and coreutils' messages: classification then fails closed (an unrecognised refusal is `wp_cli_missing` or `probe_failed`, never a wrong success).
- apvm verifies against WordPress's own state, so a site's must-use plugin or drop-in can falsify what it reads. Reads skip regular plugins, nothing more.
- Refused sudo probes are logged on the server; operators should expect those entries (§6.2).
- The administrator commands of `ownership_unfixable` act by name as root; they are safe on the plugins directory, its parents and the plugin only while no process of another account can write there: stop PHP-FPM or the web server, cron/WP-Cron, and FTP/SFTP sessions of the site's users, and the message says so (§6.8).
- The remote guard signals the login user's processes and `sudo`; sudo relays `SIGTERM` to its command only, and `SIGKILL` cannot be relayed: an identity's command that ignores `SIGTERM`, or a grandchild it leaves behind, outlives the call. A silent connection loss is bounded by the deadline (timeout + 5 s), uploads by sshd's own detection of the dead connection.
- `wp_cli` names the program that runs as the site's identity, so it is trusted configuration, like the host list. Its shape keeps WP-CLI from being wrapped in another program (§7), but a single program can be anything installed on the server.

---

## 11. NAPI surface

```ts
class SiteInventory {                                   // sync, file-backed
  static load(path?: string): SiteInventory              // default ~/.apvm/inventory.json | APVM_INVENTORY
  static empty(): SiteInventory
  readonly path: string | null;  readonly readOnly: boolean
  defaults(): JsDefaults;  setDefaults(d: JsDefaults): void
  servers(): JsServer[];   upsertServer(s: JsServer): void;  removeServer(id: string, cascade?: boolean): boolean
  sites(): JsSite[];       upsertSite(s: JsSite): void;      removeSite(id: string): boolean
  groups(): JsGroup[];     upsertGroup(g: JsGroup): void;    removeGroup(id: string): boolean
  save(path?: string, opts?: { force?: boolean }): string
      // refuses with `InventoryChanged` when the file changed since load (or, for a path not
      // loaded from, when it exists); the object keeps its changes; `force` overwrites
      // (discarding others' edits), never an inventory written by a newer apvm
  static update(fn: (inv: SiteInventory) => void, path?: string): SiteInventory
      // load → fn → save under the lock: never conflicts; a throw in fn writes nothing;
      // fn must be synchronous: a returned promise/thenable is refused (InvalidArg), its rejection handled
}
class SiteManager {
  static create(opts?: { inventory?: SiteInventory | string; controlDir?: string; jobs?: number;
                         logDir?: string }): SiteManager           // apvm family hints included; one run log per call in logDir (P5.1)
  static classifyWp(args: string[]): JsWpClassification          // 'read-only' | 'may-write' | { refused }
  probe(targets: JsTargets, onEvent?): Promise<JsProbeReport>
  listPlugins(targets: JsTargets, filter?: JsListFilter, onEvent?): Promise<JsListReport>
  status(targets: JsTargets, plugins: JsPluginSelection, opts?: { expect?: JsExpectedState; version?: string;
         variant?: string; ownership?: boolean }, onEvent?): Promise<JsStatusReport>   // report.ok / rows[].check
  isInstalled(site: string, slug: string): Promise<boolean>        // rejects `Undetermined` if it cannot tell
  isActive(site: string, slug: string, opts?: { network?: boolean }): Promise<boolean>
  install(targets, opts: { zips: string[]; ifInstalled?: JsIfInstalled; activate?: boolean; network?: boolean;
          keepSiblings?: boolean; healthCheck?: boolean; dryRun?: boolean }, onEvent?): Promise<JsReport>
  activate(targets, plugins: JsPluginSelection, opts?: { network?: boolean; keepSiblings?: boolean;
           healthCheck?: boolean; dryRun?: boolean }, onEvent?): Promise<JsReport>
  reset(targets, plugins, opts?: { activate?: boolean; keepSiblings?: boolean; dryRun?: boolean }, onEvent?): Promise<JsReport>
  deactivate(…), uninstall(…), deletePlugins(…), ownership(targets, plugins, { fix? }): Promise<JsReport>
  runWp(targets, args: string[], opts?: { allowWrites?: boolean; timeoutSecs?: number }, onEvent?): Promise<JsRunReport>
  unlock(site: string): Promise<JsLockHolder | null>
}
apvm.sites(opts?): SiteManager                                    // uses this Apvm's registry hints
apvm.installBuild(opts: { project; gitRef; variants; version?; noCache?; targets; ifInstalled?; activate?;
                  keepSiblings?; dryRun? }, onBuild?, onSite?): Promise<JsReport>
```

- **Resolve vs reject:** promises **resolve with a report** whenever work ran (per-item `outcome`/`code`, the snake_case codes of §4.5). They **reject** only on bad input or an invalid inventory (`err.code` `InvalidArg` / `InventoryInvalid` / `ConfirmationRequired` for `runWp` may-write without `allowWrites` / `Undetermined` for `isInstalled`/`isActive` when the site can't be checked), via the `spawn_future_with_callback` route `ApvmCache` already uses. Rejection codes are PascalCase, like the existing NAPI errors; they are a different layer from the item codes.
- **No prompts:** a lifecycle method call *is* the intent, and `dryRun` returns the plan.
- **Enums:** `#[napi(string_enum)]`, runtime string enums per `package.json`.
- **Generated files:** `index.js`, `index.d.ts` and `*.node` stay CI-produced.

---

## 12. Testing strategy

| Layer | What | Runs |
|---|---|---|
| Unit | Validators, quoting, script goldens (both delivery modes), ssh argv goldens, classifiers (ssh errors, WP-CLI commands), parsers, planner tables, identity table, ownership ladder, variant rules, status expectations and exit-code precedence, zip rules, headers | always |
| Transport | Real `sh -s` / `sh -c` round trips of adversarial strings (Unix); capture limits; timeouts; 20 MB stdin streaming | always (Unix) |
| Executor | `FakeTransport`: two-pass order, variant switch order, drift, transport loss, partial failures, lock + cleanup on every path | always |
| Hermetic process E2E | `fake-ssh` (runs the remote command locally), `fake-sudo`, `fake-wp` (POSIX emulator over a state dir), wired via `defaults.ssh.binary` + `PATH`; used by `apvm-sites`, CLI (`Sandbox`), NAPI vitest | always (Unix) |
| Docker E2E | Real WordPress + MariaDB + sshd + sudo + WP-CLI 2.12.0 (see below); fixture plugins zipped at test time; gated by `APVM_E2E_SITES=1` | CI Linux job + local opt-in |
| QA mirror E2E | A copy of the shared QA site (§3.7, P13): Ubuntu 24.04, nginx, PHP-FPM 8.5 + CLI 8.3, MySQL 8.0, user `ubuntu`, site `www-data` 0777; `harness.sh up --qa`, gated by `APVM_E2E_QA=1` | CI job `e2e-qa-mirror` + local opt-in |
| Network build E2E | `apvm wp install <PLUGIN> <REF>` end to end; gated by `APVM_E2E_BUILD=1` (like `crates/core/tests/build_e2e.rs`) | manual / optional CI |

Docker E2E setup: `tests/e2e/sites/` (built in P0; full reference in its `README.md`).
- **Driving it:**
  - `harness.sh up|down|env|ssh|reset|logs`.
  - One compose project per checkout.
  - Tests read `eval "$(harness.sh env)"` (`APVM_E2E_SITES=1`, SSH host/port/key/known_hosts/config).
  - `harness.sh reset [SITE…]` restores a site's files and database, and the shared state checks touch, in ≈ 0.3 s.
  - One `verify.sh` at a time (a lock); it resets before every group and on interrupt.
- **Users** (key-only):
  - `deploy`: the documented least-privilege sudoers of §6.2, plain `(ftpuser)` form.
  - `mixed`: the explicit `(ftpuser : www-data)` form, plus a password rule `sudo -n -l` still lists.
  - `plain`: no sudo.
  - `pwsudo`: sudo with a password.
  - `ttyreq`: NOPASSWD with requiretty.
  - `fishy`, `zshy`, `tcshy`, `dashy`: unusual login shells (`www-data` rights).
  - `noisy`: `.bashrc` prints to stdout and stderr.
  - `ftpuser`: no sudo, member of `www-data`.
  - `root`: for `runuser`.
- **Sites:**
  - `single`: `www-data:www-data`, plus a must-use plugin and a drop-in.
  - `multi`: a subdirectory multisite with subsite `sub1`.
  - `ftpsite`: `ftpuser:www-data`, dirs `2775`, files `0664`, in a `0750 ftpuser:www-data` home, so `deploy` needs root `stat`.
- **Samples:** `verify.sh` saves OpenSSH stderr samples under `<results>/ssh-stderr/` (`APVM_E2E_RESULTS_DIR`, default `.state/results`).

Fixture plugins (directories under `fixtures/plugins/`, zipped at test time with one top-level folder; the harness uses `lib/fixture_zip.py`, Rust tests the `zip` crate):

| Fixture | Purpose |
|---|---|
| `basic` | Activation sets an option, uninstall removes it |
| `guarded` + `guarded-pro` | BackWPup-style family: shared main-file guard, class and data; no activation hook but an install routine on `init` when the stored version differs (§3.1); an uninstall guard; events are logged in `apvm_fx_guarded_log`. `guarded-pro` (main file `guarded.php`, like `backwpup-pro/backwpup.php`) has variants `de`/`en`, told apart by `inc/License.php` (`fixtures/variants/`). Tests inject `PluginHints`. Used for coexistence (both installed, both active), switch, and independent removal |
| `network-only` | `Network: true` activation |
| `parent` / `child` | `Requires Plugins` ordering |
| `fatal-activate` | Activation fails |
| `fatal-load` | Site breaks while it is active (health check, recovery); can be reactivated after a no-load deactivation |
| `writes-content` | Activation writes into `wp-content/` (side-effect ownership) |

Rules: `APVM_CACHE_DIR` and `APVM_INVENTORY` point at temp locations; the full validation suite runs every phase; `npm test` + `npm run typecheck` run when napi changes; existing tests are never edited to pass.

---

## 13. Stack

| Item | Version | Notes |
|---|---|---|
| Rust | edition 2024, MSRV 1.97.0; local 1.99.0 | `std::fs::File::lock` |
| tokio | 1 (1.53.2) | `process`, `time`, `sync` |
| serde / serde_json | 1 (1.0.229 / 1.0.151) | |
| thiserror | 2 (2.0.21) | |
| tracing | 0.1 (0.1.44) | |
| zip | 8, `deflate` (8.6.0) | `by_index_raw`, `enclosed_name` |
| sha2 | 0.11 (0.11.0) | |
| tempfile | 3 (3.27.0) | |
| which | 8 (8.0.6) | |
| clap | 4 (4.6.7) | trailing `--` args for `wp run` |
| indicatif | 0.18 (0.18.6) | `MultiProgress` |
| napi / napi-derive / napi-build | 3 (3.14.2) / 3.6.12 / 2 | |
| @napi-rs/cli · vitest · typescript | 3.10.8 · 5.0.3 · 7.0.2 | |
| **New crates.io deps** | **none** | `apvm-sites` is a workspace crate in the root `Cargo.toml` |
| Remote | POSIX `sh`, coreutils/findutils (`mktemp`, `tee`, `stat`, `find`, `chgrp`, `chmod`, `df`), WP-CLI ≥ 2.12.0 (the version P0 verified; older ones get a probe warning), `sudo` when owner/group ≠ the SSH user's, optional `runuser` | documented |
| Local | OpenSSH client (≥ 7.6 for `--trust-new-host-key`) | Windows 10+ ships one |
| E2E | Docker Engine ≥ 25 + Compose ≥ 2.23.1 (`configs.content`); `wordpress:7.1.3-php8.4-apache`, `mariadb:12.3.3` (LTS) and the Dockerfile frontend 1.27.1, pinned by digest; WP-CLI 2.12.0 (SHA-512); host side: bash ≥ 3.2, OpenSSH, python3 ≥ 3.9 | PHP 8.4, not 8.5: WP-CLI 2.12.0 raises deprecations on 8.5 (§3.5) |
| E2E, QA mirror (P13) | `ubuntu:24.04` by digest (`sha256:562111b8…29e6b` on 2026-11-30; re-check at implementation); Ubuntu nginx 1.24 and MySQL 8.0; `ppa:ondrej/php` PHP-FPM 8.5 + CLI 8.3 (key pinned by fingerprint); WordPress 7.2-RC3 (core zip SHA-256) and plugin zips by SHA-256; WP-CLI 2.12.0 (SHA-512) | Matches QA (§3.7), not latest: WordPress 7.1.5 is the latest stable. APT versions unpinned; `qa.facts` fails on major.minor drift only |

---

## 14. Phases

**Definition of done (every phase):** its **Goal** is met, its **Tests** exist and pass, and it:
- passes the full validation suite: `cargo fmt --check`, `clippy -D warnings`, `cargo test`, `cargo doc --no-deps`, plus `npm test` + `npm run typecheck` when napi changes;
- updates `SKILL.md` + `references/sites.md` in the same change when it touches the CLI surface (CLAUDE.md);
- documents every public item.

Phase-specific extra conditions appear as **Done when**.

Tracks: **lib** = `apvm-sites`/core, **cli**, **napi**.

### P0 — E2E harness and ground truth ✅ (implemented 2026-10-09, audited 2026-10-11, CI green 2026-10-11)
- **Goal:** a reproducible WordPress-over-SSH target (users, sites and fixtures of §12), with every §3.5 item verified.
- **Changes:**
  - `tests/e2e/sites/`:
    - `compose.yaml`, `harness.sh`, `verify.sh`, `README.md`, `.gitignore`;
    - `lib/{common.sh, verify.sh, fixture_zip.py}`;
    - `checks/{harness,sudo,perms,shells,wpcli,family,ssh}.sh`;
    - `target/{Dockerfile, entrypoint.sh, apvm-e2e.sh, sudoers, sshd_config, vhosts.conf}`;
    - `fixtures/{plugins,variants}/…`;
  - `.github/workflows/ci.yml` job `e2e-sites` (`harness.sh up` + `verify.sh`, results uploaded; gates `CI`);
  - a **temporary** `push` trigger for `feat/site-deployment` in `ci.yml`, so CI runs on this branch before its PR exists (`commit-artifacts` stays develop-only); P12 removes it;
  - §3.5 results recorded in this plan, which is adjusted in revisions 4 and 5.
- **Done when:** the harness is healthy locally and in CI; `verify.sh` passes, or each deviation is recorded and the plan adjusted.
- **Result:** 43 asserted checks pass on macOS and Ubuntu clients, plus the optional real-BackWPup check locally; 2 INFO checks record versions and a network-dependent timeout. The deviations are marked ⚠ in §3.5 and resolved in revisions 4 and 5. CI (run 38189801662) passes every job, `e2e-sites` included, with the same 43 checks; its first run caught two bugs, both fixed (revision 6).
- **Depends:** — · **Parallel:** P1.x, P2.x, P3.1

### P1 — Foundations (lib) ✅ (2026-10-12)

#### P1.1 — Crate, inventory model, validation, hint types ✅ (implemented 2026-10-11, audited 2026-10-12)
- **Goal:** the pure data layer.
- **Changes:** root `Cargo.toml`; `crates/sites/{Cargo.toml, README.md, src/{lib,error,problem,hints,layout}.rs, src/allowlist/{mod,net,paths}.rs, src/inventory/{mod,model,validate,tests}.rs, tests/inventory.rs}`.
- **Tests:** accept/reject tables per rule; CRUD integrity; serde round-trips; unknown field rejected; newer `version` read-only; `PluginHints` validation (a family needs ≥ 2 slugs; a slug belongs to one family; variant names unique; markers are allowlisted relative paths).
- **Done when:** the crate builds with no `apvm-*` deps (since rev 15: only the leaf `apvm-process`) and every validator is covered.
- **Result:** `crates/sites` with `Inventory` (strict parse, located validation, version handling, CRUD that keeps it valid), `PluginHints`, `layout` names, `Error` + `Code`, and the value rules in `allowlist/` and located problems in `problem.rs`. The refinements are in revisions 7 and 8 (audit). Tests: 105 unit tests, including a randomized property test of the always-valid invariant; 4 integration tests on the §7 example; 2 doctests. Unit tests also guard against any `apvm-*` dependency. Line coverage is 99.7%; the rest is an unreachable serialization error.
- **Depends:** — · **Parallel:** P0

#### P1.2 — Inventory persistence ✅ (implemented and audited 2026-10-12)
- **Goal:** safe load/save/update.
- **Changes:** `inventory/io.rs` (lock, atomic `0600` write, `update`, symlink refusal, `env_override`).
- **Tests:** missing file = empty; located errors; `0600`; no partial file; two concurrent `update`s both land; symlink refused; env override.
- **Result:** `io::{load, save, update, env_override}` with std only (`File::lock`), new errors `InventoryIo`/`InventoryNotAFile`/`InventoryFile` and the `inventory_io` code; details in §7 and revisions 9 and 10. Tests: 51 unit, 4 integration (concurrent updates from 4 processes, `APVM_INVENTORY` from a child environment), 1 doctest; the 3 concurrency tests fail with the lock disabled. Windows: clippy-clean for `x86_64-pc-windows-msvc`. Known limits (low): a FIFO swapped in between the check and the open can block a `load` (only the same user can, in `~/.apvm`; fixing needs `libc`); a crash mid-save can leave a hidden `0600` temp file. Revision 11 bounds the lock wait (10 s, `inventory_locked`).
- **Depends:** P1.1 · **Parallel:** P1.3–P1.5, P3.1

#### P1.3 — Settings merge and targets ✅ (implemented and audited 2026-10-12)
- **Goal:** `ResolvedSite` + `Targets` resolution.
- **Changes:** `inventory/resolve.rs`.
- **Tests:** precedence table; union/order/dedupe; empty selection error; same-WordPress warning.
- **Result:** `Inventory::{resolve_server, resolve_site, resolve_targets}`, `Targets`, `ResolvedTargets` (+ `TargetWarning::{NoSites, SameWordPress}`), `Setting<T>` + `SettingSource`, `ResolvedServer`/`ResolvedSsh`/`ResolvedSite` (`Serialize`, `#[non_exhaustive]`, built only in the crate) and the `BUILTIN_*` constants; rules in §4.2 and revisions 9 and 10. Errors reuse `invalid_input`, located like `groups[1]`. Tests: 27 unit (every field at every level; all 8192 selections of a sample inventory against an independent model, warnings and first error included) and 3 integration tests on the §7 example. Open: whether a site's `command_timeout_secs` overrides the 900 s install timeout (decide in P8.2); warnings have no stable code yet (add with P5's `--json`).
- **Depends:** P1.1 · **Parallel:** P1.2, P1.4, P1.5, P3.1

#### P1.4 — Core: slugs, variant markers, families → `PluginHints` ✅ (implemented and audited 2026-10-12)
- **Goal:** core describes its plugins to `apvm-sites`.
- **Changes:**
  - `crates/core/Cargo.toml` (`apvm-sites`);
  - `Builder::plugin_slug(variant)`, `Builder::variant_marker(variant)`, `Builder::family_traits()` (all with defaults returning "none", so custom builders don't break), implemented for BackWPup/WP Rocket/Imagify per §3.1;
  - `ProjectRegistry::{plugin_hints, project_for_slug}` and `Apvm::plugin_hints`;
  - `apvm info` shows slug + marker per variant; `SKILL.md`.
- **Tests:** declared values equal §3.1; hints validate; `info` output.
- **Result:** the three `Builder` methods (default `None`), declared for BackWPup/WP Rocket/Imagify and checked against all 43 cached artifacts (pro-de/pro-en markers match exactly one variant in each of the 19 pro zips); `ProjectRegistry::{plugin_hints, project_for_slug}`, `Apvm::plugin_hints` (both `Result`, §8.1), `Project::plugin_slugs`, new `projects/hints.rs`, `Error::Sites` + napi `GenericFailure` mapping; `apvm info` shows slugs, markers and a `Family:` section; SKILL.md and READMEs match the real output. Tests: §3.1 table as independent literals, hint validation, invalid custom declarations, `info` helpers and 2 end-to-end `info` tests. Adding `Error::Sites` to core's (not `#[non_exhaustive]`) `Error` breaks exhaustive matches downstream, as `Skill` did in a minor release.
- **Depends:** P1.1 · **Parallel:** P1.2, P1.3, P1.5, P2.x, P3.x

#### P1.5 — Package inspection ✅ (implemented and audited 2026-10-12)
- **Goal:** `PluginPackage::inspect(path, &hints)` per §6.10.
- **Changes:** `package/{mod,headers,rules,archive,layout}.rs`.
- **Tests:**
  - generated zips covering every rule (single root ✓, files at root ✗, two roots ✗, `__MACOSX`, `..`/absolute/backslash ✗, symlink ⚠);
  - headers: missing `Plugin Name` ✗, several headered ⚠, beyond 8 KiB ignored, CRLF, multibyte at the boundary (no panic);
  - bomb caps; unsupported compression → clear error; SHA-256;
  - variant detection from markers.
- **Result:** `PluginPackage` (`path`, `size`, `sha256`, `uncompressed_size`, `slug`, `main_file`, `headers`, `variant`, `warnings`), `PluginHeaders`, `VariantDetection`, `PackageWarning`, `PackageDefect`, the limits as constants, and `Error::PackageInvalid` (`package_invalid`); rules in §6.10 and revisions 9 and 10. Uses the workspace's `zip` 8.6.0 (deflate only) and `sha2` 0.11.0. Tests: every rule and defect on generated zips, the libzip/PclZip differential shapes, ZIP64, headers, marker boundaries, a 9 000-zip fuzz test, a public-API test; all 43 cached artifacts inspect as §3.1 says (~80 ms each, release). `inspect` is synchronous CPU + I/O: async callers use `spawn_blocking`. Residual (low): a non-UTF-8 name without the UTF-8 flag is written differently by libzip and PclZip; it never affects the folder structure or the slug.
- **Depends:** P1.1 · **Parallel:** P1.2–P1.4, P2.x, P3.x, P4.x

#### P1.6 — Inventory conflict detection (lib) ✅ (implemented and audited 2026-10-12)
- **Goal:** a save that cannot lose another process's edit, for callers that keep an inventory in memory (revision 12).
- **Changes:** `inventory/io.rs` (+ tests): `Fingerprint` (opaque: SHA-256 of the exact bytes read, or missing; `sha2` is already a dependency), `load_tracked(path) -> Result<(Inventory, Fingerprint)>` (one read: the inventory and the fingerprint come from the same bytes), `save_if_unchanged(path, &Inventory, &Fingerprint) -> Result<Fingerprint>` (under the lock: re-read safely, compare, write, return the new fingerprint); `Error::InventoryChanged { path }` + code `inventory_changed`; README.
- **Tests:** unchanged → saved, new fingerprint returned and usable for the next save; changed by another writer → `inventory_changed`, file untouched; deleted since load, or created when it was missing → refused; a byte-identical rewrite is not a conflict; read-only (newer) inventory refused; busy lock → `inventory_locked`; the conflict reproduced across two processes.
- **Result:** `io::{Fingerprint, load_tracked, save_if_unchanged, update_tracked, TrackedUpdate}`; `io::save` returns a `Fingerprint`; `Error::InventoryChanged` (`inventory_changed`); README. Audit changes in revision 13. Tests: 25 new unit tests (every case above, plus a deleted directory, a file grown past the cap, a no-op `update` in between, forced-save and `update_tracked` chaining, a failed write retried with the same fingerprint, a symlinked path, and 6 threads that reload on conflict until every edit lands, with conflicts asserted to happen), 2 cross-process tests (a child's edits between load and save, `Fingerprint::missing()` over a file a child created), 1 doctest. Each guard (the comparison, the comparison under the lock, the read-only check, the pre-lock look, the size-cap mapping, the returned fingerprints) was removed in turn and a test failed every time. The threaded test passed 40 of 40 runs. Windows: clippy-clean for `x86_64-pc-windows-msvc`. Workspace: 1 533 tests green. Rev 14 (P2.4 audit): `update_tracked_with` (the change gets the loaded bytes' fingerprint), `check_path`, a pre-lock target check in `save`/`update*`, and a forced save refuses a newer target.
- **Depends:** P1.2 · **Parallel:** P1.3–P1.5, P2.1–P2.3, P3.x

### P2 — Inventory front ends

#### P2.1 — cli: `apvm server` + `server defaults` ✅ (2026-10-12)
- **Goal:** manage servers offline.
- **Changes:**
  - `crates/cli/Cargo.toml`; `paths.rs` (`inventory_file`, `ssh_control_dir`, `sites_logs_dir`); `main.rs` (dispatch, env override);
  - `commands/{mod,server,inventory}.rs`, `commands/server/{fields,render,tests}.rs`; `prompt.rs` (shared `confirm`; `uninstall.rs` and `cache.rs` move onto it, wording and tests unchanged); `status.rs` (`warn_line`);
  - `.claude/skills/apvm-cli/{SKILL.md, references/sites.md}`; `skill/embedded.rs` (`SKILL_FILES`); `crates/cli/README.md`; `tests/cli_inventory.rs`; `tests/cli_lifecycle.rs` (`SKILL_FILES`); `tests/common/mod.rs`.
- **Tests:** add/edit/show/list/remove; defaults set/unset; invalid input → exit 1; `--json`; `--cascade`; `APVM_INVENTORY`; `0600`.
- **Audit notes (rev 10):** every edit goes through `io::update` (lock → load → change → save), never `load` then `save`, which can lose a concurrent edit. Map error locations like `sites[1]` / `all_sites` to the flags the user typed (`--site`, `--all-sites`).
- **Result (rev 14):** every field is declared once (`server/fields.rs`: one exhaustive `Field::spec()` table; clap structs destructure every flag under `#[deny(unused_variables)]`), so a dropped flag cannot silently do nothing. `commands/inventory.rs` holds the shared plumbing for P2.2/P2.3/P4.3/P5 (`Failure` with codes and remedies, `name_flags`, an injectable `Console`, JSON documents). `--json` failures print `{"schema":1,"error":{code,message,problems}}` on stdout and `Error:` on stderr. Relative `--key`/`--known-hosts`/`--ssh-config`/`--ssh-binary` values warn only when they change. The audit's 17 surviving mutants (of 27) led to the table tests (every flag read from clap saved and reported, every set + unset refused, every relative path warned once); 35/35 mutants are now killed. Not done here, carried to P2.2/P5: mapping target locations (`sites[1]`, `all_sites`) to `--site`/`--all-sites`, since no `server` command takes targets. A refused change on a missing inventory still leaves the `0700` directory and an empty `0600` lock file (library behavior, documented).
- **Depends:** P1.2, P1.3 · **Parallel:** P1.4–P1.6, P2.4, P3.x

#### P2.2 — cli: `apvm site` ✅ (2026-10-12)
- **Goal:** manage sites offline (the probe arrives in P4.3).
- **Changes:** `commands/site.rs`; `SKILL.md`.
- **Tests:** as P2.1, plus `--wp-cli` tokens, `--run-as`/`--owner`/`--ownership`, filters.
- **Audit notes (rev 14):** reuse `commands/inventory.rs` (`Failure`, `name_flags`, `Console`, `confirm_change`) and the one-table field pattern of `server/fields.rs`; `remove` re-checks the confirmed record under the lock like `server remove`.
- **Result (rev 15):** `apvm site add|edit|list|show|remove`, no SSH. Each field is declared once (`site/fields.rs`, clap structs destructured under `#[deny(unused_variables)]`); the one-table pattern and the confirm-then-recheck removal became shared modules (`commands/inventory/{field_table,removal}.rs`), and `server` moved onto them with byte-identical output (35 commands compared against the old binary). `--wp-cli` is split at ASCII whitespace, refused tokens named `--wp-cli[i]`. `--group` on `add`/`edit` joins existing groups in the same locked change and never leaves one (leaving is P2.3). `list --server/--group`: union within a flag, intersection across, an unknown id is an error. `show` prints effective settings with their source; `--json` embeds `ResolvedSite`. `remove` re-checks the site and its groups under the lock. Remedies name flags: root refusals add `--allow-root` advice only when root is the actual cause (re-validated with root allowed), with wording that depends on whether the edit revoked `allow_root`; an unknown group says groups have no CLI yet and gives the inventory path and the minimal `{"id":…,"sites":[]}` shape (switch to `apvm group list` in P2.3). Library: `auto`/`login` are keywords in any letter case for `run_as` (and `auto` for `owner`), like `root`; an inventory holding such a value is now `inventory_invalid` on load. 3 audit rounds; 14/14 mutants killed. Carried to P4.3/P5: mapping `sites[i]`/`all_sites` locations to `--site`/`--all-sites`.
- **Depends:** P2.1 · **Parallel:** P2.4, P3.x

#### P2.3 — cli: `apvm group` ✅ (2026-10-13)
- **Goal:** manage groups.
- **Changes:** `commands/group.rs`; `SKILL.md`.
- **Tests:** add/edit/remove; unknown site rejected; site removal updates groups.
- **Result:** `apvm group add|edit|list|show|remove`, no SSH (`commands/group.rs`, `group/{fields,render,tests}.rs`), on the shared `field_table` (notes only) and `removal` modules. Sites (`add <ID> [<SITE>…]`, `edit --add/--remove`) are repeatable and comma-separated; each must exist (`--remove` too), checked under the lock after the group's own checks (read-only inventory, taken or invalid id, notes: as `site add/edit` report their record first), so the first unknown one is `site '…' does not exist` + `'apvm site list' shows the sites`, never `sites[i]`. A repeat counts once; adding a member or removing a non-member is a no-op (`Group '…' is unchanged.`, nothing written); members keep their order, new ones go last; one site in `--add` and `--remove` is refused. `edit` also takes `--unset notes` (not in §5.2 before: an empty `--notes` is refused, so notes could not be cleared). `list`: `ID SITES MEMBERS`; `--json` documents hold the records as stored (`{"groups": […]}`, `{"group": {…}}`). `remove` keeps the sites and re-checks the whole group (members and notes) under the lock (`inventory_changed`). The unknown-group remedy is now `'apvm group list' shows the groups` for every command (the P2.2 hand-edit hint and inventory-path line are gone). Site removal leaving groups was already in the library and `site remove`; now covered end to end with `group list/show` (also `server remove --cascade`). Tests: 58 unit (47 command, 6 field-table, 5 render: parsing, every flag clap defines, membership, reports, whole commands on temp files, confirm-then-recheck races, read-only/invalid files, `0600`) and 10 integration tests (round trip, missing file, usage, unknown ids, contradictions, piped `y`, site/server removal, read-only, `APVM_INVENTORY`, 8 concurrent `edit --add` processes). Audit: the group's own refusals now come before an unknown site; the skill's `description` + `when_to_use` (1 545 characters) were cut under Claude Code's 1 536-character listing cap, now guarded by a test. Workspace: 2 076 tests green.
- **Depends:** P2.2 · **Parallel:** P2.4, P3.x

#### P2.4 — napi: `SiteInventory` ✅ (2026-10-12)
- **Goal:** the inventory from Node.
- **Changes:** `crates/napi/Cargo.toml`; `sites_inventory.rs`, `sites_types.rs`, `sites_input.rs` (strict reading of JS records, like `cache_input.rs`); `error.rs` (shared code mapping); `lib.rs` docs; `__tests__/sites-inventory.test.ts`, `__tests__/setup.ts` (per-file temp `APVM_INVENTORY`); `crates/napi/README.md`; library `io::{update_tracked_with, check_path}`.
- **Behavior (revision 12):**
  - `load(path?)` uses `io::load_tracked` and remembers the path and fingerprint; `empty()` remembers none.
  - `save(path?, { force? })`: the target is `path`, else the loaded path, else the default (`APVM_INVENTORY`, else `~/.apvm/inventory.json`). The expected state is the remembered fingerprint when the target is the loaded path (compared as absolute paths), else "missing", so `empty().save()` never wipes an existing inventory. Without `force` it calls `io::save_if_unchanged`; with `force`, `io::save` (which refuses a newer target, readable or not). On success the object tracks the target and the fingerprint the call returned (never one from a reload, which could hold another process's later edit) and returns the path. On `InventoryChanged` nothing is written and the object keeps its changes. A loaded read-only (newer) inventory always rejects `save` with `InventoryReadOnly`. Comparing absolute (not canonical) paths can report a false `InventoryChanged` (`/tmp/x` vs `/private/tmp/x` on macOS): safe, documented.
  - Paths are checked as given with `io::check_path` before `absolute()` (Unix keeps `..`; Windows normalizes and adds the drive).
  - `static update(fn, path?)`: `io::update_tracked_with` (the callback's object tracks the fingerprint loaded under the lock; no re-read); `fn` gets a `SiteInventory` over the locked copy and must be synchronous. A throw in `fn` writes nothing and is rethrown as is (beware napi's pending-exception pitfalls). It returns the saved inventory, tracked with the `TrackedUpdate` fingerprint. Calling `save`/`update` on the same path inside `fn` fails with `InventoryLocked` after 10 s (documented, tested), never deadlocks; only then does the `InventoryLocked` message name the `update()` callback. A promise or any thenable returned by `fn` is refused (`InvalidArg`, nothing written) and its rejection is handled through the `Promise.prototype.then` captured when the addon loads (per JS environment), so a subclass overriding `then`/`catch` cannot crash Node either (only a throwing species constructor can). After a throw or refusal, the object `fn` received keeps its edits, and saving it is guarded like any save.
  - Records are read strictly: unknown, non-enumerable or wrongly typed keys, list fields that are not plain arrays, and non-whole or out-of-range numbers are `InvalidArg`; a lone surrogate becomes U+FFFD.
  - Rejection codes: `InventoryChanged`, `InventoryLocked`, `InventoryIo`, plus the existing inventory codes.
- **Tests:** round-trip; validation errors with `err.code`; `APVM_INVENTORY` from `process.env`; `save` → `0600`; a second process edits between `load` and `save` → `InventoryChanged`, the file keeps that edit, the object keeps its own, reload + reapply + save succeeds; `force` overwrites; `empty().save()` over an existing file refused; chained saves on one object; `update` from parallel workers all land; a throwing `fn` writes nothing.
- **Result (rev 14):** sync API (`update` must call `fn` on the JS thread under the lock; a writer blocks the event loop for at most the 10 s lock wait plus `fn`). Added `readOnly`. Codes: library `invalid_input` → `InvalidArg`, the rest PascalCase. Audit tests added: async throw in a child process (no unhandled rejection), thenables, every `force`-less spelling (`{}`, `{force: undefined}`, `null`, …) stays guarded, forced save over newer files (both kinds), trailing `.`/`..`, no lock file for refused targets, non-enumerable keys, lone surrogates, a lock held by another process (no callback hint), escaped objects, Windows path semantics (`#[cfg(windows)]`, not compiled locally: the napi crate's C dependencies cannot cross-build from macOS; CI covers it). 68 JS tests; every audit and re-audit mutant killed. New `crates/napi/src/intrinsics.rs` (`module_exports` hook).
- **Depends:** P1.3, P1.6 · **Parallel:** P2.1–P2.3, P3.x

### P3 — Remote execution (lib)

#### P3.1 — Script builder ✅ (2026-10-12)
- **Goal:** typed, framed scripts for both delivery modes (§6.1).
- **Changes:** `remote/{mod,quote,script,identity,statement}.rs` (prefixes incl. `-g`, closed `RootCommand`, `UploadScript`, crate-internal `Statement`/`Body`), `remote/tests.rs` (real shells); `allowlist/paths.rs` (`wp_cli` shape rule moved here, `wp_cli_arg`, `upload_value`).
- **Tests:**
  - render goldens; adversarial round-trips through real `sh -s` and `sh -c` (Unix); outer layer through the locally available shells (skipped if absent);
  - `UploadScript` accepts only `^[A-Za-z0-9._/+-]+$` values (so `'` and `\` are rejected at construction); its templates are single-line and contain neither `\\` nor `\'`;
  - every script is one brace group whose first command is `LC_ALL=C`, and a cut at any byte runs nothing (real shells); identity commands never contain a shell (`sh -c`) under sudo or runuser;
  - the hermetic WP-CLI argv: `env -u … WP_CLI_CONFIG_PATH=/dev/null PAGER=cat <wp_cli> --skip-packages --exec='umask(umask() & ~0<g>);'`, with `<g>` from the plugins dir mode (golden per mode); the argument-refusal table (§6.12); `+id` chown; `sudo -n -u root`; a 30 s per-child timeout.
- **Audit notes (rev 8):** `path` and `plugins_dir` may hold `'`, `$`, `*` and spaces, so they are only ever POSIX-quoted in stdin scripts, never put in an `UploadScript`. Variant needles may hold `'` and `\`.
- **Result (rev 14):** public `remote::{quote, Nonce, FileMode, AccountName, Identity, RootAccess, OwnerIds, PluginEntry, RootCommand, WpCli, Script, UploadScript}`; refused values are `invalid_input` with a located problem; no new dependencies (the nonce uses std's randomly keyed `RandomState`). Audit and re-audit changes in revision 14. Verified in Debian 12 with sh, dash, bash, zsh, ksh, mksh, yash (ASCII only: it cannot read non-ASCII input under `LC_ALL=C`), busybox ash, and fish, tcsh, csh as login shells, against real WP-CLI 2.12.0.
- **Depends:** P1.1 · **Parallel:** P1.2–P1.5, P2.x, P0

#### P3.2 — Transport trait, capture, local shell, fake ✅ (2026-10-12)
- **Goal:** run scripts and capture results safely.
- **Changes:** `remote/{transport,capture,local}.rs`, `#[cfg(test)] fake.rs`.
- **Tests:** caps; timeout kills the child; 20 MB stdin hash round-trip; nonce behind noise; 255 remap.
- **Audit notes (rev 14):** unframe by the line exactly equal to the nonce (P3.1's test helper `after_nonce` shows the rule); a missing nonce line is a failure, never "no output" (startup files that eat the start of stdin are caught that way).
- **Result (rev 15):** `remote::{Transport, BoxFuture, Request, Delivery, Payload, Exit, Execution, Captured, PayloadError, unframe, STDOUT_LIMIT, STDERR_LIMIT}`; crate-internal `local::run` (P3.3's runner) and `#[cfg(test)]` `LocalShell` and `fake::{FakeTransport, Reply}`. `Exit::Status` is never 255 (`TransportFailed`; 254 = a command's 255); `Execution::new`/`Captured::new` are public so other crates can implement `Transport` (P8.5). `payload()` is `Ok` only for an exit status and an uncut stdout: `NonceMissing { stdout_truncated }`, `Truncated`, `Interrupted { exit }`. `stdin_written()` means handed to the transport, not received (staging verifies by SHA-256). Upload files are opened `O_NONBLOCK` (a FIFO swapped in cannot hang the call), type-checked on the opened handle, then streamed; a missing/forbidden/wrong-kind path is `invalid_input`, a read failure `process_failed`. Output gets a 2 s settle after exit. **Process handling moved to the new leaf crate `apvm-process`** (user decision): core's `process.rs` moved there unchanged in behavior (core re-exports `ProcessScope`); sites spawns through `apvm_process::spawn`, so every child is recorded in the caller's `ProcessScope` and killed by napi's teardown at `process.exit()`; a failed `wait` forgets the tokio handle (no signal to a reused PID); on Linux the held child is pinned by a pidfd; the stop-then-kill window when the killer itself dies is documented. Tests check that every recorded PID disappears (a merely stopped tree fails); verified on macOS, Linux (slim container) and Windows clippy. 3 audit rounds. Obligations: P3.3 decides which environment variables `ssh` gets (`GITHUB_TOKEN`/`GH_TOKEN` are inherited today) and maps a spawn `NotFound` to `ssh_missing`; P5.1 runs each `tokio::spawn`ed site task inside `ProcessScope::current()`; P5.4 runs `SiteManager` calls under napi's `CallGuard`; P6.2 checks `exit()` and treats `NonceMissing` after a mutation as unknown → re-read.
- **Depends:** P3.1 · **Parallel:** P4.1, P1.x, P2.x

#### P3.3 — SSH transport ✅ (2026-10-13)
- **Goal:** the real transport with actionable errors.
- **Changes:** `remote/{ssh,classify}.rs`; `tests/support/fake-remote/fake-ssh`.
- **Tests:** argv goldens across precedence; Windows argv; classification table from P0's stderr samples (§3.5, both OpenSSH versions; noise lines ignored; `ssh_*` only when ssh exits 255, so remote stderr with the same phrases never matches); hermetic fake-ssh; E2E (connect, unknown host key, `accept-new`, wrong key).
- **Audit notes (rev 8):** jump hosts only get `-l`, `-p`, `-F` and `-v` from the main connection (verified). `BatchMode`, `StrictHostKeyChecking`, `UserKnownHostsFile`, `IdentityFile` and `ConnectTimeout` must reach them through a generated `-F` config, or apvm chains the hops itself; otherwise a hop can prompt, or use `~/.ssh/known_hosts`. The ProxyCommand that ssh builds for a ProxyJump runs through the user's `$SHELL`; the §7 allowlists keep the `-F` path, the ssh program and the hops literal there. Never combine `accept-new` with a known_hosts file that does not persist: at use, refuse a `known_hosts_file` that exists but is not a regular file (a symlink to `/dev/null` passes the §7 rules).
- **Result (rev 16):** `remote::{SshTransport, SshOptions, HostKeyPolicy, classify, SshFailure, SshFailureKind, host_key_notices, HostKeyNotices}` (`HostKeyNotices { recorded, not_saved, refused_certificate }`, audit 5), `Execution::script_started`, codes `ssh_missing`, `ssh_auth_failed`, `ssh_host_key_unknown`, `ssh_host_key_changed`, `ssh_unreachable`, `ssh_timeout`, `ssh_connection_lost`, `ssh_failed`, errors `SshMissing`, `SshUnusable`, `SshConfigFile`, `Ssh`; files `remote/{ssh,classify}.rs`, `remote/ssh/{config,files,tests}.rs`, `remote/classify/tests.rs`, `tests/ssh_e2e.rs`, `tests/support/fake-remote/fake-ssh`, the harness checks `ssh.jump-host-options`, `ssh.jump-host-shell-startup`, `ssh.jump-host-isolation`, `ssh.known-hosts-persistence`, `ssh.generated-config-rules`, `ssh.agent-isolation`, `ssh.system-config-include` (`checks/ssh.sh`, `lib/client_{jump,known_hosts,system_config}.sh`) and a `ssh_e2e` step in CI's `e2e-sites`. `tempfile` moved from dev-dependencies to dependencies (already in the workspace); no new crates.io dependency. Design and verified facts: revision 16 and §3.5 "Verified in P3.3". `local::run` takes a `Launch` (program, args, environment changes, directory).
  - **Tests:** argv goldens with every SSH field at the defaults and server levels (and nothing a hop needs on the command line); the generated file for Unix and Windows paths; `%`, quoting and refused paths with their field; `~`, relative paths and no home; the checks at use (missing key or config, a group-writable config, a known_hosts link to `/dev/null` or a directory, read-only file or directory with `accept-new`); `-G` output parsing; ssh's environment; through `fake-ssh` (hermetic, Unix): the argv and file ssh gets (`0600`, its absolute path when shell-literal and its bare name otherwise, alone in a private `0700` directory where ssh runs), the pinned options for a client that knows them and none for an older one (a `-old` link to `fake-ssh`), the file gone after the call, a timeout and a dropped call (ssh's process tree gone too), uploads, a missing or unusable ssh, `accept-new`, every failure class, a lost connection after the script started; classification of 28 real samples from five OpenSSH versions with noise around them (10.1's post-quantum warning included), remote stderr with ssh's phrases never classified. E2E (`ssh_e2e`, 9 tests): a script, a 1 MB upload read back, an unknown host key refused then recorded with `accept-new`, a changed key (strict and accept-new), a wrong key, a closed port, a jump host (both keys known; hop key missing → the strict-checking message, proving the hop read apvm's file; `accept-new` recording both), an ssh_config with `SessionType none`, `StdinNull yes`, `ForkAfterAuthentication yes` (from 8.7) and a 1 s `ChannelTimeout` (from 9.6) (a script, a silent 3 s command, an upload and a jump host still work), and a timed-out call through a jump host (the hop's ssh seen while it runs, gone after). Ran on macOS (OpenSSH 10.3p1), and in containers on the harness network with Debian 13 (10.0p2; the whole crate's tests as a non-root user) and Ubuntu 24.04 (9.6p1); audit 2 ran it (a static musl build, as a non-root user) with 7.6p1, 8.2p1, 8.7p1, 8.9p1, 9.2p1, 9.6p1, 10.0p2 and 10.6p1. `verify.sh`: 49 pass, 2 INFO, 1 SKIP (the optional real-BackWPup check), `ssh.jump-host-shell-startup` and `ssh.agent-isolation` added by audit 2. Audit 3 added: OpenSSH's rule for included files on mode and owner; default includes kept when missing, left out when unreadable, a system file others may write refused at `ssh_config_file`; the private directory's base (configured, a shell-literal temporary directory, else a sticky root `/tmp`); through `fake-ssh` (a `-sysconf` link names its own directory as ssh's), the system file included and read, refused when group-writable (nothing runs, nothing left behind), left out when unreadable, the defaults read again for another program, eight concurrent calls in eight directories, and no directory left after a failed `-G`; the classifier samples of a key file others can read (10.3p1, 7.6p1), which explain only a refused login; E2E (now 11): that key file (`ssh_auth_failed` with the `are too open` line), and a transport without `ssh_config_file` that reads the sandbox's `~/.ssh/config` and includes this machine's real system file (the one E2E test that reads it); `verify.sh` check `ssh.system-config-include` (now 50 pass, 2 INFO, 1 SKIP). Audit 4 added: the vendor system file under `/usr` (its path; chosen only when the system file is missing or a dangling link and it exists, an unreadable system file still wins); the two `fake-ssh` tests that read this machine's system file now use the `-sysconf` link; classifier samples (now 34) of a key that differs from the one known for the address (7.6p1, 9.6p1) and of a revoked key (`@revoked`, `RevokedHostKeys`; 10.3p1); E2E (now 12): a key marked `@revoked` (strict and accept-new: `ssh_host_key_changed`). The whole E2E suite also ran in an openSUSE Tumbleweed container (10.5p1, as a non-root user, the system file `/usr/etc/ssh/ssh_config`), and a probe there reached the target through a `Host` alias that only an `/etc/ssh/ssh_config.d` drop-in defines; the crate's tests pass there too (590, as a non-root user, `/bin/sh` bash 5.3). A container needs an init process (`docker run --init`) for the process-tree tests: without one, PID 1 never reaps the killed processes, whose zombies `kill -0` still finds. Audit 5 added: classifier samples (now 62) of every class whose phrases it added or changed, on the versions whose wording differs (7.6p1, 8.2p1, 9.6p1, 10.0p2 glibc and musl, 10.3p1: connect errors, resolver failures, SSH-1 and unreadable banners, a reset handshake, a banner that never comes, a hop that forwards nothing, a server that opens no session, host certificates refused, an unreadable `RevokedHostKeys` file, a key file that is no key, a missing ssh_config key, a bad option, a ProxyCommand's ssh asking nobody), the host key classes needing ssh's closing host key line, line-start phrases, the trailing banner line after a hop, summaries skipped, the `refused_certificate` notice; `-T` on the `-G` run and a failed run's first non-noise line; `UpdateHostKeys yes` for ssh's own known_hosts files when the client defaults to it (the `-old` link like 8.2p1 does not); the vendor copy only for `/etc/ssh/ssh_config`; E2E (now 13): ssh's own known_hosts files learn the target's other host keys as plain ssh does (10.3p1: all three; a client before 8.5 nothing); `ssh.system-config-include` also asserts Debian's exception for a file its owner's private group may write. Audit 6 added: the cause read from ssh's last `\r\n` message (real banner samples from six clients: a refused login, a close during authentication, a lost session, a remote shell that printed and exited 255; constructed orders ssh cannot print; a line ending with `\n` after ssh's last message, a stderr cut mid-line, an explanation only from ssh's own lines), the whole-line host key refusal, a hop's channel timeout as `ssh_timeout`, `host_key_notices` ignoring a remote copy of ssh's notices; the 62 samples unchanged.
  - **Known limits:** a `ProxyCommand` in the user's ssh_config (not a ProxyJump) is the user's own command and gets none of apvm's options; ssh and the commands ssh_config makes it run (ProxyCommand, `Match exec`) run in the call's private directory, so relative paths there resolve against it (and find nothing); a `UserKnownHostsFile` in ssh_config is ignored (set `known_hosts_file`); the system ssh_config is included as a user file, so a relative `Include` inside it would be read from `~/.ssh` (the systems tested, macOS included, use absolute ones), and one owned by another user or writable by its group or others, which ssh alone reads unchecked, is refused (`invalid_input` at `ssh_config_file`: set one of your own); a default ssh_config this user cannot read is left out, as ssh skips it; when the system ssh_config does not exist, its vendor copy under `/usr` (`/usr/etc/ssh/ssh_config`) is included if it exists, as openSUSE's ssh reads it (verified on Tumbleweed only; a stock OpenSSH never reads that file, and no other system is known to ship one); Windows: argv and file rendering are unit-tested and clippy-clean, the runtime is not verified (Win32-OpenSSH's `-G` output, its reading of `/` paths, and its ACL check of included files, which apvm does not read); a Windows temporary directory whose path is not shell-literal (a user name with a space) gives ssh the file's bare name, so a jump host's shell startup that changes directory would break it (no shared literal directory to fall back to); so does a configured directory (`SshOptions::with_config_dir`) on any system, and a Unix temporary directory that is not shell-literal when `/tmp` is not root's and sticky. The temporary directory (or the configured one) is trusted, as by every program that writes there: one that others may write without the sticky bit would let them swap the private directory for theirs. A bare `binary` (`ssh`) is resolved through `PATH` at every call, but its defaults are read once per transport: a `PATH` that later finds another ssh keeps the first one's pinned options. An ssh_config's other settings stay the user's: `GlobalKnownHostsFile`, `KnownHostsCommand` and `VerifyHostKeyDNS` can add trusted host keys, `IdentityFile` adds keys after the inventory's (a FIDO key of the user's offered after apvm's may ask for its PIN on the terminal), `SendEnv`/`SetEnv` send what they name (apvm's environment, as the user's ssh would; a top-level `SendEnv -*` cannot help, later `SendEnv` lines add up), `UpdateHostKeys yes` adds the server's other host keys, proven by the known one, to apvm's known_hosts file (`ask` is skipped under `BatchMode`), `PKCS11Provider`/`SecurityKeyProvider` load the user's libraries (no PIN prompt under `BatchMode`). With `accept-new` and no `known_hosts_file`, a missing `~/.ssh` is refused, naming the directory and the fix (ssh 8.4+ would create it; older ones run without keeping the key). Only a `ProxyJump` hop is covered: a `ProxyCommand` of the user's that runs ssh can still prompt on the terminal apvm runs in. ssh stays in apvm's session so that Ctrl+C reaches it (`apvm-process`); apvm forwards no signals, so a new session (`setsid`) would leave ssh running after Ctrl+C, and dropping only the controlling terminal (`TIOCNOTTY` in the child) loses Ctrl+C on macOS though not on Linux (audit 3, §3.5): a Linux-only fix would need `unsafe` `pre_exec` code and make a prompting ProxyCommand fail on Linux while it asks on macOS (revisit when the front ends handle signals). It opens no ssh-askpass dialog (`SSH_ASKPASS_REQUIRE=never`, 8.4+). A key file of this user's that others can read is ignored by ssh (one owned by another user is not checked) and reads as `ssh_auth_failed` whose line names the file and its mode (an agent holding the key still logs in, so apvm does not refuse such a file). A remote shell killed by a signal looks like a lost connection (exit 255, empty stderr). The classifier reads ssh's last message, the last line ending with `\r\n` (audit 6): a server's login banner or a remote startup file's stderr (`\n`) decides nothing, but a server that sends `\r\n` itself, after its host key passed, can pass its text for ssh's; a remote shell that prints and exits 255 before the nonce line is `ssh_failed` with that text. A ProxyCommand of the user's whose ssh has `StrictHostKeyChecking yes` refuses an unknown key with the same lines as a ProxyJump hop: `ssh_host_key_unknown`, though `--trust-new-host-key` cannot reach that ssh. A host certificate an `@cert-authority` line rejects is `ssh_failed` under strict checking, but with `accept-new` ssh trusts its plain key as new and the call runs (OpenSSH's own fallback; `host_key_notices().refused_certificate` says so). Debian's and Ubuntu's ssh include a file of the user's that only its private group may write; apvm refuses such an `ssh_config_file` (upstream's rule: `chmod go-w`). `UpdateHostKeys yes` ends the file whenever the inventory names no `known_hosts_file` and the client defaults to it (8.5+), also when an ssh_config sets `VerifyHostKeyDNS yes`, which turns plain ssh's default off (with a key verified by secure DNS alone, ssh then records the server's proven keys in apvm's known_hosts file; plain ssh would not), and over an ssh_config's `UpdateHostKeys` that applies only in ssh's final pass (`Match final`, or a `Host` block for a name `CanonicalizeHostname` produced): apvm's line is read in the first pass, and a `Match final` around it would force a final pass, which changes which `Host` blocks apply (audit 6, verified with `-G`). `Connection closed by <ip> port <n>` during authentication (a server's `LoginGraceTime`) reads as `ssh_unreachable` (ssh prints the same before the banner exchange).
  - **Obligations:** P3.4 puts `ControlMaster`/`ControlPath`/`ControlPersist` into the generated file in place of `ControlMaster no`/`ControlPath none` (`config.rs` `FIXED_OPTIONS`); top-level options reach hops, so it decides whether hops multiplex (scope them with `Match`/`Host` if not); the file is already double-quoted with `%` doubled, which the rev 8 `ControlPath` note asks for; a ControlPersist master outlives the call and its file (it does not reread it); `UpdateHostKeys yes` stays the file's last line, after the includes (audit 5). P4.2 maps `classify()` to the probe's codes, `Exit::TimedOut` to `timeout`, and uses `script_started()` after mutations. P4.3 maps `--trust-new-host-key` to `HostKeyPolicy::AcceptNew`, reports `host_key_notices` (a `not_saved` key as a warning; a `refused_certificate` as a warning that the recorded key bypassed the certificate authority), and adds remedies per code and kept line (§3.5 "Classification table", audit 5; never `--trust-new-host-key` for `ssh_failed`, whose host key lines it cannot fix or would bypass; for `ssh_host_key_unknown`, add that a ProxyCommand's own ssh is not reached by it, audit 6) (unknown key: `--trust-new-host-key`; changed: `ssh-keygen -R` for the name or, when the line says `differs from the key for the IP address`, the address it names; a line that says `revoked`: no `ssh-keygen -R`, which would drop the revocation, only investigate; a group-writable `ssh_config_file`: `chmod go-w`; a `%` in a known_hosts path: set `known_hosts_file` elsewhere; `ssh_auth_failed` whose line ends in `are too open.`: `chmod 600` the key; the system ssh_config refused at `ssh_config_file`: set one of your own).
- **Revision 20 follow-up (2026-11-30):** a timed-out or cancelled call left the server side running (two audits; one more orphaned `sudo … grep` per run). Fixed by the remote guard (§6.1 item 7): stdin scripts hold stdin open and end their session's process group on EOF or a deadline; `RemoteDeadline`, `Request::script` sets it; `fake-ssh` runs the remote command in its own session (as sshd); E2E `a_timed_out_call_leaves_nothing_running_on_the_server`, `a_dropped_multiplexed_call_leaves_nothing_running_on_the_server` (fail without the guard).
- **Depends:** P3.2, P1.3 · **Parallel:** P4.1

#### P3.4 — Multiplexing and per-server limits ✅ (2026-10-13)
- **Goal:** fast repeated execs within `MaxSessions`.
- **Changes:** `remote/mux.rs`, per-server semaphore.
- **Tests:** option goldens; long-path/Windows fallback; E2E `ssh -O check` live after the first exec.
- **Audit notes (rev 8):** ssh splits `ControlPath` on whitespace and expands `%` and `${}` in it. Double-quote it and double its `%`: the front end's home directory may contain spaces.
- **Result (rev 17):** `remote::{Multiplexing, NoMultiplexing, ServerLimits, CONTROL_PERSIST_SECS}`, `SshOptions::{with_control_dir, with_server_limits, control_dir, server_limits}`, `SshTransport::multiplexing()`; files `remote/{mux,limits}.rs`, `remote/mux/tests.rs`; `config.rs` takes the sharing lines in place of P3.3's `ControlMaster no`/`ControlPath none` (same position, so `UpdateHostKeys yes` stays last) and quotes the control directory (`%%`, `${` refused); `config::destination` (the argv's `-l -p -J -- host`). No CLI or napi surface change (front ends pass `~/.apvm/ssh-mux` from P4.3/P5), no new dependency. Design: §6.1 items 9 and 10.
  - **Decisions:** multiplexing needs a caller's control directory (§8.1: no default locations); calls never become masters: a starter of their own (`-N`) does, so no call's process tree holds the shared connection (audit round 2); only direct connections are shared: through a jump host or a ProxyCommand ssh hides the proxy's messages once `ControlPersist` is set (audit round 3); the tag keeps calls with another key, known_hosts file, host key policy, ssh_config, program or jump list off a master authenticated under other options (a strict and an `accept-new` call get two masters); an unusable directory, a too-long path and Windows turn it off rather than fail (ssh would fail every call: a bind error other than "exists" is fatal, verified); the semaphore is per inventory server id, waits in order, and is taken before the call (not counted in its timeout); the classifier treats the verified fallback lines as noise: `mux_client_request_session: session request failed: …`, `mux_client_request_session: read from master failed: …`, `muxclient: master hello exchange failed`, `ControlSocket … already exists, disabling multiplexing` (any other `mux_client_request_session:` line keeps its diagnosis).
  - **Verified** (macOS 10.3p1; Debian 10.0p2 in the target; Ubuntu 7.6p1, 8.2p1 and 9.6p1 in containers on the harness network): the master forks into its own session with stdio on `/dev/null`, so the first call returns at once (also through a jump host, whose `ssh -W` lives on with `/dev/null` stderr); `%%` in `ControlPath` is a `%` and quotes keep spaces, `${HOME}` is expanded (so refused); 86 bytes bind on macOS and 90 on Linux, one more exits 255 (`unix_listener: path "…" too long for Unix domain socket`); later calls share the connection (same `SSH_CONNECTION`); eleven calls at once through one master all run, the refused one printing the two fallback lines; a jump host gives two masters; a stale socket (master killed) is replaced silently; a master killed during a call ends it with exit 255 and an empty stderr (`ssh_connection_lost` after the nonce).
  - **Tests:** 22 new unit tests (the crate's lib 599 → 621; 629 after the audit, 636 after round 2, 644 after round 3, 652 after round 4, 656 after round 5): the mux goldens (lines, `%` quoting, every off reason and its message, the limit at and past its edge, Windows), tag stability and separation, RFC 4648 base32, the directory rule (mode, owner, link, file) and its creation, probe and refusals; `ServerLimits` (limit held, per server, clones share, default 4); the classifier's fallback lines around every real sample; through `fake-ssh`: the file with the sharing lines, its tag stable and different for `accept-new`, the directory made `0700`, the off cases (no directory, `multiplex: false`, too long, others may write) with the call still running, and at most 2 calls at once with a limit of 2. E2E (`ssh_e2e`, now 16; 17 after the audit, with the relay test; 19 after round 2, with the killed-call cascade and the stopped master; still 19 after round 3, the jump-host master test replaced by a jump host's unknown key with multiplexing requested; 20 after round 4, with `Match command`; 21 after round 5, with a slow `Match exec`): a master `ssh -O check` finds live after the first call (none before), later calls and a 1 MB upload over it, a non-multiplexing server on its own connection, a jump host and its server with one master each, a master killed mid-call (`ssh_connection_lost`, then a new master). `verify.sh` check `ssh.multiplexing` (`lib/client_mux.sh`, 10.0p2: the 90/91-byte limit, a live master, a shared connection, MaxSessions fallback, a jump host's two masters; the `ssh` group ran: 11 pass, 1 INFO). Windows: clippy-clean for `x86_64-pc-windows-msvc`; the runtime is off there by design.
  - **Audit (rev 17, 2026-10-13; no high, one medium):** **a master whose TCP died silently** (medium; a Wi-Fi/VPN switch, a NAT reset, sleep; reproduced with a relay that swallows a live connection) stalled every call about 75 s (`ServerAliveInterval 15` × `CountMax 4`) before `mux_client_request_session: read from master failed: Broken pipe` and a fallback, and a call with a shorter timeout ended `TimedOut`: now shared connections use keep-alives 5 s × 3 (measured stall 19.6 s), `ControlPersist 15s`, and a call that timed out before its script started runs `ssh -O stop` on its master (running calls go on, the next call starts a new master; E2E through the relay: the next call takes under 4 s, 13.6 s without the stop); **a stopped or wedged master** (low) delays a call by the connect timeout, then `muxclient: master hello exchange failed` and a fallback (verified): that line and `read from master failed` are noise now (samples); **the 37-byte directory budget on macOS** (low): an opt-in `SshOptions::with_tmp_control_fallback()` uses `/tmp/apvm-mux-<uid>` (sticky root `/tmp` only, same checks) when the control directory is too long (a library still picks no location on its own); **ancestors** (low): every directory above the control directory (resolved) must be this user's or root's and not group- or other-writable unless sticky; **`config_text()` side effects** documented (it creates the directory and binds a test socket); **equality** (low): `SshOptions` no longer derives `PartialEq` (two `new()` had different limits), `ServerLimits::shares_slots_with` replaces its pointer `==`; tests added for a slot freed by a timed-out and a dropped call, FIFO order, the `-O stop` (fake-ssh `-O`, `stall`) and its absence after a started call or without sharing; docs say a queued call waits without a bound. `verify.sh` `ssh.multiplexing` also asserts the stopped master's line and `-O stop`.
  - **Audit round 2 (rev 17, 2026-10-13; one high, two medium):** **a killed call cut every call riding its master** (high; reproduced on 10.3p1): a call that became the master kept the jump host's `ssh -W` (or a ProxyCommand: nc, cloudflared, SSM) as its own child, so apvm's kill of a timed-out or dropped first call killed the connection the others rode (exit 255 mid-script, outcome unknown, even mid-mutation): now calls are clients only (`ControlMaster no`), and a starter of their own (`ssh … true`, `ControlMaster auto`, `ControlPersist 15s`) makes the master, whose carrier is left to init (verified: the `ssh -W` re-parented to init; E2E: a first call through a jump host timed out and killed, a second call on the same master finishes; with calls as masters the second call exits 255, so the test reproduces the bug); **5 s × 3 keep-alives** (medium) would cut a 900 s install on a 15–20 s blip: now 10 s × 3 (item 7); **a stopped or wedged master never recovered** (medium): it answers neither calls nor `-O stop` and runs no keep-alives; now `-O check` (3 s cap) or a call's `muxclient: master hello exchange failed` removes its socket (path from `ssh -G`, only this configuration's socket in the checked directory) and the next starter replaces it (E2E: a `SIGSTOP`ped master replaced, the next call within 12 s; without the removal it fails); lows: the noise rule narrowed to the verified tails; `-O stop` and a dead hop documented; plan drift fixed (generated-file row, decisions, `Cargo.toml` comment, the harness's `ControlPersist`); flaky thresholds widened (8 s, a lower bound on time for the limit test, 3 s for the started-call test); `fake-ssh` logs a control command's argv as received (`-J` checked) and answers `-O check` (no master unless `master live`); the opt-in fallback's base is injectable in tests (never the real `/tmp`); the `0775` home case documented.
  - **Audit round 3 (rev 17, 2026-10-13; one high, two medium):** **a jump host's failure lost its reason** (high; verified on 10.3p1): with `ControlPersist` ssh sends the ProxyCommand's (`ssh -W`'s) stderr to `/dev/null`, so the starter of a master through a jump host with an unknown key failed with only `Connection closed by UNKNOWN port 65535` (noise: `ssh_failed` instead of `ssh_host_key_unknown`), likewise a refused login or an unknown name, and `accept-new` hop notices vanished; `fake-ssh` printed them anyway: now multiplexing is off when `ssh -G` shows a `proxyjump` or `proxycommand` (`NoMultiplexing::Proxied`, `ProxyUnknown` when `-G` fails; checked once per configuration), `fake-ssh` answers `-G` (`controlpath`, `proxyjump`, `proxycommand`), the E2E checks a jump host's unknown key with a control directory (`ssh_host_key_unknown`) and keeps the killed-call regression (B untouched, nothing shared), and `verify.sh` shows the lost reason; **the starter's `true`** (medium) kept the master's carrier in the starter's tree until `true` ended and ran a ForceCommand: now `-N` (verified: exit 0 in 0.1 s, the master live, the server's host key notice on stderr); **serialized starters** (medium): N calls to an unreachable server failed one after another, up to N connect timeouts: now calls that waited take a failed or unanswered start's result (`Gate`; fake-ssh: 4 calls fail in one 2 s start, not 8 s; one master for 4 concurrent calls), and the start's time is documented as outside the call's timeout; lows: a socket is removed only on the hello-failed line (a check that gets no answer starts nothing; `-O check` never times out on a stopped master, verified, so the call's own hello failure decides), a timed-out starter's partial stderr is kept, `SshTransport::call` split, the `%C` assumption and the races documented, fake-ssh models a stopped master (`-O check` hangs, a call prints the hello line) and `-N`/`-G`.
  - **Audit round 4 (rev 17, 2026-10-13; three medium):** **a stuck master never recovered before OpenSSH 9.6** (medium; 8.9p1, 9.2p1: no hello-failure line, the call hangs, `-O stop` too): a check with no answer in 3 s now means a stuck master, whose socket is removed (same guards), and the call (and its waiters) runs with `ControlPath none` (fake-ssh `master hang`: the call returns at once and the socket is gone); **a starter that lost a race** (medium; 8.9p1) waited as a plain `ssh -N` until killed at connect + 15 s: now its stderr is watched and it is stopped on `already exists, disabling multiplexing`, then checked again (fake-ssh `race`: done in well under 30 s; without the stop, 30.5 s), and the gate is process-wide per control directory and tag; **`Match command`/`Match sessiontype`** (medium; 10.3p1) could send calls through a proxy that `-G` and `-N` never showed: `-G` now runs for a call (`sh -s`) and for a master (`-N`), and a proxy in either, or a different host, user, port or socket, turns multiplexing off (`SessionDependent`, `Unresolved` when `-G` fails; E2E with `Match command "sh -s"` + `ProxyJump`: off; with the plain `-G`, on, so the test catches it; fake-ssh `command-host`); lows: the hello-failure line counts only as ssh's own line (`\r\n`) before the script started; the `-G` verdict expires after 30 s (documented); waiters get a failed start without its host key notices; the socket probe also makes a hard link (OpenSSH links its socket into place), and a starter's 255 that classifies as `ssh_failed` lets the call run on its own; timing margins widened.
  - **Audit round 5 (rev 17, 2026-10-13; five low):** `ssh -O check` reads the whole ssh_config first, so a `Match exec "sleep 4"` made every call `Stuck` and removed a healthy master's socket (10.3p1, 8.9p1): apvm now connects to the socket itself and waits up to 3 s for the master's hello (verified on 10.3p1: 25 bytes at once from a live master, nothing from a stopped one, a refused connection on a stale socket; E2E with `Match exec "sleep 4"`: the second call rides the first's master); the socket path is the one `ssh -G` expands for a call (it must be one of apvm's, else multiplexing is off, `Unresolved`), and the `-G` result is cached for 30 s, failures too; a re-look after a lost race that finds a stuck master takes the stuck path; the hello failure line counts when it is ssh's own (`\r\n`), whether or not the call's script then ran on its own connection (it does); fake-ssh starts a stand-in master (python3, hello to every connection, gone after 15 s idle) and prints the hello failure only when `ControlPath` is not `none`; new tests: a call that meets a stuck master itself, a remote copy of the line removing nothing; the orphan-unlink churn of a resumed stuck master documented; `run_until`, `mux::control_socket` and `shared_call` split.
  - **Known limits:** a master outlives apvm (up to 15 s idle) and is outside every `ProcessScope` (napi's `kill_all` does not reach it); a master keeps the options it started with (an ssh_config or known_hosts edit applies to the next master); calls already waiting on a master whose connection died stall until its keep-alives give up (30 to 40 s) or their own timeout; a stopped or wedged master costs the next call 3 s (no hello) before it runs on its own connection, and if it resumes and exits later it removes its successor's socket (that master runs on unreachable until idle, and one more is started); while calls already on it wait the connect timeout (9.6+) or hang until their own timeout (before 9.6); a shared connection that a blip of over about 30 s cuts ends its calls as `ssh_connection_lost` (unknown outcome after a mutation; a call's own connection tolerates about a minute); a start's time (up to the connect timeout + 15 s) and the wait for the configuration's process-wide gate come before a call's own timeout; a starter that races another process's and finds its master live runs as that master's client, and its `-N` opens a session (a login shell with no stdin, which ends at once; a ForceCommand runs then); looking for a master costs one connection to its socket per call; the control directory check is stricter than OpenSSH's (a `0775` home or `~/.apvm` with a user-private group turns multiplexing off; `chmod g-w` fixes it); the ancestor check resolves links once (a link swapped afterwards is not seen); the limit counts one process's calls only (another apvm or the user's own sessions on the same master can still meet `MaxSessions`, which then costs a connection, not the call); a master's socket left by a killed apvm is replaced (a stale one when `-O check` fails, a stuck one after a call's hello failure); apvm recognizes its sockets by `%C` being 40 hex digits (a SHA-1 on every client checked, 7.6p1–10.3p1; a client that changed it would only leave a stuck master's socket in place); servers behind a jump host or a ProxyCommand, or resolved differently for a call and a master, are never multiplexed; an upload's remote command (`sh -c '…'`) is not resolved, so a `Match command` that tells uploads apart is missed; the `-G` result (also a failure to resolve) is reused for 30 s (an included file edited, or a `Match exec`/`localnetwork` answer that changed, within that time is not seen), and `Match exec` commands run twice per check; host key notices of a failed start are reported by the call whose starter met them, not by the calls that waited for it.
- **Depends:** P3.3 · **Parallel:** P4.x

### P4 — WordPress driver and probe

#### P4.1 — lib: WP-CLI commands and parsers ✅ (2026-10-12)
- **Goal:** typed `wp` argv and robust parsing.
- **Changes:** `wp/{mod,command,parse,state,snippets}.rs`.
- **Tests:** argv goldens per command, **asserting the banned flags never appear**; parser fixtures (clean, notice-prefixed incl. the PHP 8.5 deprecation line, notice-suffixed (shutdown), HTML error, truncated, empty, unknown status, single-file plugin, must-use and drop-in rows).
- **Result (rev 15):** `wp::{WpCommand, CommandKind, WpSite, Slug, StagedZip, Resolved, PluginList, PluginRow, PluginStatus, Lookup, CommandOutput, Parsed, Notices, OutputDefect, SiteFacts, WpCliVersion, BootCheck, RequiresPlugins}`, `wp::parse::{plugin_list, regular_plugins, cli_version, site_facts, requires_plugins, boot_check}`, `wp::snippets::{SITE_FACTS, REGULAR_PLUGINS}` (constant `eval` snippets, §10), code `wp_command_failed`. Pure; every argv goes through P3.1's `WpCli`.
  - **Commands:** typed values only; one plugin per process, never `--all/--exclude/--deactivate/--uninstall/--activate` (goldens). Lifecycle commands and `requires_plugins` take a `Resolved` plugin (`PluginList::resolve`: a unique regular `Found` only), so no command can name a slug WP-CLI's fetcher would take for another plugin; `--no-load` skips by WP-CLI's own plugin name (`get_plugin_name`), not the slug (verified: `--skip-plugins=hello.php` still loads Hello Dolly). `StagedZip` is built from `(remote_tmp_dir, mktemp name, n)`. `CommandKind`: `is_read` (plugins skipped: retried, no lock), `loads_plugins` (boot check and mutations: locked, never retried), `changes_files` (install, uninstall, **reset**, delete).
  - **Lookups follow WP-CLI's fetcher** (`$name.php === $file || $file === $name || dirname($file) === $name`), never display names (WP-CLI renames regular plugins whose names repeat: `twofiles/a.php` → `twofiles/a`). `Lookup::{Absent, Found, Ambiguous, Shadowed, Unreadable}`: `plugin list` hides a regular plugin behind a must-use plugin or drop-in at `<slug>.php` or `<slug>` (verified: an active Hello Dolly vanished), and prints `null` for non-UTF-8 file names, which WP-CLI can still act on; both read as undetermined until `REGULAR_PLUGINS` (raw `get_plugins()`, with lossless `file_hex`) resolves them. apvm never acts on a non-UTF-8 file.
  - **Parsers:** a strict line grammar (a state machine, bounded memory and lookahead) skips PHP diagnostics, multi-line messages, PHP and Xdebug traces and BOMs around exactly one payload and returns them as notices; it refuses a non-zero exit, empty or notice-only output, HTML, any other line (remedy names wp-config.php, must-use plugins, drop-ins or php.ini), two payloads, cut or invalid JSON, cut line payloads (no trailing newline), stdout flagged truncated, missing/unknown/duplicate/mistyped fields, and duplicate files. Site facts are observations (absolute paths and URLs without control characters, canonical or not; `content_dir_realpath` added): a value must pass its own argument rule before it becomes one. The boot check passes on exit 0 plus exactly one `http(s)://` line with a host; a changed siteurl is a warning; it catches fatals, `die()`, HTML and empty output, not a plugin faking a boot. `requires_plugins` mirrors WordPress 7.1.3's `sanitize_dependency_slugs`; `PluginRow::dependency_slug` mirrors `convert_to_slug` (`hello.php` → `hello-dolly`).
  - **Fixtures:** 38, captured from the P0 harness (WP-CLI 2.12.0, PHP 8.4.26; PHP 8.5.11 and Xdebug 3 for their lines) except the synthetic ones listed in `wp/parse/tests.rs`. Four audit rounds (two HIGH "Found X while WP-CLI acts on Y" cases fixed by making them unbuildable).
  - **Obligations:** P4.2 sets `with_stdout_truncated` from the transport and maps `OutputDefect::Failed` to `not_wordpress`/`wp_not_installed`; P5/P6 treat `Ambiguous`, `Shadowed` and `Unreadable` (after `REGULAR_PLUGINS` fails) as undetermined, never absent, and block them for mutations; P6.1 orders by `requires_plugins` mapped through `dependency_slug`; `--all` reports rows it cannot resolve instead of skipping them silently (conservative: `slug_of` gives none when the WP-CLI name is ambiguous, e.g. `a.php` next to `a/b.php`). A `Resolved` is unique in *a* parsed list, not tied to a site: P4.2's session binds the list to its `WpSite`, and P6.2 re-reads under the site lock before each mutation. `--no-load` skips every plugin sharing the target's WP-CLI name (a WP-CLI limit): the plan warns when another row (regular or of an unknown status) shares it (`PlanWarning::NoLoadSkipsOthers`, P6.2); P7.2 prints it. Filters (`all_plugins`) apply to lifecycle commands but not to the reads: only an entry a site deliberately adds could redirect `uninstall`/`delete` (site code, §10 known limits).
- **Depends:** P3.1 · **Parallel:** P3.2–P3.4

#### P4.2 — lib: probe, identity (owner + group), session ✅ (2026-10-13)
- **Goal:** §6.2 end to end.
- **Changes:** `wp/probe.rs`, `remote/identity.rs` (decision table), `session.rs`; `tests/support/fake-remote/{fake-wp, fake-sudo}`.
- **Tests:**
  - exhaustive identity table (including every group row); probe over `FakeTransport` for every §6.2 failure code;
  - E2E:
    - `deploy` → `www-data` via `sudo -u -g`; `deploy` on `ftpsite` → `ftpuser:www-data` (root `stat` for the probe);
    - `ftpuser` login (no sudo) → no prefix; `chgrp` only when the post-install check finds offenders (none with umask `0002` on the setgid tree); `root` → `runuser -u -g`;
    - `plain`/`pwsudo` → `sudo_password_required`; `mixed` targeting `www-data` (listed by `-l`, needs a password) → `sudo_password_required`; `ttyreq` → `sudo_requiretty`; `deploy` with `run_as` = a user outside its rules → `sudo_not_allowed`;
    - a `WP_PLUGIN_DIR` that differs from `<path>/wp-content/plugins` (set in wp-config.php) → `plugins_dir_mismatch`, and the identity is unchanged; with `plugins_dir` pinned → probe passes;
    - an explicit `owner` that does not own the plugins dir → `plugins_dir_mismatch`;
    - a hostile `~/.wp-cli/config.yml` and package for the identity have no effect on the probe;
    - `fishy`/`noisy` work.
- **Audit notes (rev 8):** decide root by the resolved uid/gid 0, never by name (`toor`, numeric ids). Names read from the server (`stat %U/%G`) must pass the §7 user rule before they reach argv or an `UploadScript`: remote names such as `a b` or `x'y` exist. Check that `cli version` really is WP-CLI (`WP_CLI_VERSION`), since `wp_cli` is chosen by the operator.
- **Audit notes (rev 14):** parse the six-line `stat` (`%u %g %a %F %U %G`, one per line, `RootCommand::stat_ownership`'s contract): decide by ids, refuse anything but `directory`, `UNKNOWN` = no name; names must pass `AccountName`. The login user's stat uses the same format; verify the BSD `stat -f` equivalent. Set `WpCli::allow_root` exactly when the identity's uid is 0 (test it). Independent probe steps need per-statement status capture added to `remote/statement.rs`'s `Body`, or one `Script` per step; build the exact-shape probe with `WpCli`.
- **Result (with the audit's fixes):** `wp::probe::{probe, SiteProbe, HostFacts, PluginsDir, ProbedIdentity, Capabilities, UpgradeDir, ProbeFailure, ProbeWarning, site_timeout, DEFAULT_TIMEOUT}`, `remote::{plan_identity, IdentityFacts, IdentityPlan, Candidate, Creation, Reference, Account, LoginAccount, DirOwnership, SwitchTools, IdentityRefusal, RootRole, NamedRole, SudoRefusal, SudoRefusalKind}`, `Session` (+ `CommandRun`, `SitePlugins`, `SiteTarget`, `TargetOp`), `CommandKind::targets_plugin`; crate-internal `remote/{steps,inspect,call}.rs`; codes `sudo_*`, `owner_is_root`, `plugins_dir_mismatch`, `wp_cli_missing`, `not_wordpress`, `wp_not_installed`, `plugins_dir_not_writable` (a probe warning), `timeout`, new `probe_failed`; errors `Probe`, `Timeout { started }`, `Killed`, `ScriptNotRun` (no nonce line: `ssh_failed`). No new dependencies.
  - **Steps:** one round trip each. Independent statements run in one script (`remote/steps.rs`: each statement's status, stdout and stderr framed by `<nonce> <i> <status>` marker lines; a missing marker is `probe_failed`, never a guess). H runs as the login user: `id -u/-g/-un/-gn/-G`, `printenv SHELL`, `command -v` of sudo, runuser, sha256sum, shasum, openssl and `wp_cli[0]`, the walk of the plugins dir plus a diagnostic `stat -L -c '%u⏎%g⏎%a⏎%F⏎%U⏎%G' --`, `id -u` of the `run_as`/`owner` users; a BSD retry (walk with `stat -f '%u%n%g%n%Mp%Lp%n%HT%n%Su%n%Sg'`, verified on macOS: `0755`, `Directory`, `Symbolic Link`, ids printed for names) only when `-c` is refused as an option (audit 2), other failures are `probe_failed`; the directory is read by the walk (step H row of §6.2: one `sh` process, `cd -P` per component, `pwd -P` + `stat .`; links only when root or the login user own them and their directory, which neither group nor others may write; audit 1: site code could replace `plugins` with a link to the login user's home; audit 2: a separate `realpath` and `stat` left a swap window); `Permission denied` → root's `stat` (`sudo -n -u root`, GNU/busybox only, refuses anything but a directory), then, immediately before W, the identity's own walk must find the owner and group root read (`PluginsDirChanged` otherwise), and its physical path becomes the reference path. I tries the table's candidates in order with the exact `WpCli` shape (`cli version`; `--allow-root` exactly when the candidate's uid is 0); a sudo refusal moves to the next candidate (warning `IdentityFallback`), and when all are refused the first is classified (§6.2 table; `sudo -n -l -u U [-g G] true`, or `… -u root stat` for root's `stat`), the message naming the sudoers line to add; sudo-rs's messages are recognized too (§3.5); a sudo failure whose stderr was cut by login noise is `probe_failed`; phrases count only on lines sudo prints (`sudo:`, `sudo-rs:`, `Sorry, user`). W reads `SITE_FACTS`; WP-CLI's own `Error: This does not seem to be a WordPress installation.` → `not_wordpress`, `'wp-config.php' not found.` / `The site you have requested is not installed.` → `wp_not_installed` (captured on the harness), other failures stay `wp_command_failed`; `WP_CLI_VERSION` must equal `cli version`'s, else `wp_cli_missing`. O compares `realpath(WP_PLUGIN_DIR)` with H's path (`plugins_dir_mismatch`, naming the unchanged identity). C (`test -w`/`-d`, `df -Pk`) only warns, also when its output cannot be read (`ChecksUnreadable`, nothing assumed writable).
  - **Identity table** (`remote/identity/decision.rs`, pure): reference = the dir's owner/group or the explicit `owner` (its user must own the dir by uid, its group must be the dir's group by name, else `plugins_dir_mismatch`); root decided by ids (owner uid or identity uid 0) unless `allow_root` (`owner_is_root`); a gid-0 group drops `-g` instead (audit 2); `U == L`: no prefix, or `sudo -u L -g G` first when `G ≠ Lg` (not on a setgid directory whose group `L` is in: audit, a refused sudo was logged and mailed every probe); `U ≠ L`: `runuser` for a root login that has it, else `sudo -u U -g G` then `sudo -u U` (`CheckAfter`), else `sudo_missing`; accounts without a usable name (`UNKNOWN`, a BSD id, a name failing `AccountName`) cannot be switched to (`invalid_input`); `run_as: login` never switches; a `run_as` user switches the prefix only, the reference stays the directory's (or `owner`'s), so `AtCreation` only when the identity's uid is the reference owner's and it runs with `G`. `Creation::{AtCreation, CheckAfter}` tells P6.3 whether the post-install check must expect repairs.
  - **Session** (`session.rs`): `Session::open` probes, then `run` executes `WpCommand`s as the identity; `CommandRun::output` sets `with_stdout_truncated` from the transport (P4.1 obligation); transport failures go through `remote/call.rs` (exit 255 → `classify()`, `Exit::TimedOut` → `timeout` with `started` from `script_started()`, P3.3 obligation). `plugin_list`/`regular_plugins` return `SitePlugins` bound to the session; commands that name a plugin (`targets_plugin`) run only through `Session::run_on(&SiteTarget, TargetOp)`, which accepts a target only from its own session; `Session::run` refuses them (P4.1 obligation; `Script`/`Transport` stay public, outside the session's guard); `Session::new` is crate-only, so a public caller cannot pair a probe with another server's transport.
  - **Deviation:** step H runs no generic `sudo -n -l`. The identity's sudo is tried directly in step I (a refusal is logged by sudo, as any refused probe), and `sudo -n -l -u U [-g G] <command>` runs only after a refusal, to classify it; the table needs no listing to decide.
  - **Audit 3:** the walk resolves a trusted link's target itself (`readlink`; absolute targets restart from `/`, relative ones continue, `..` moves to the physical parent; every component checked; more than 40 links: exit 75), uses every component as `./<name>`; a walk that cannot enter a directory the diagnostic `stat -L` sees (a 0750 plugins dir; dash's `cd` gives no reason) is denied, so root's `stat` reads it; a login or sudo target whose primary group is gid 0 is refused without `allow_root` (`RootRole::PrimaryGroup`; `id -g` as a `-g`-less sudo identity); E2E tests restore the harness with a drop guard.
  - **Audit 4:** a link target keeps its trailing newlines (`readlink … && echo /`, verified on dash and macOS sh); a `-g`-less sudo identity's `id -g` runs before WP-CLI runs as it (only those candidates pay the round trip), a sudo refusal of it is classified, a non-numeric answer is `probe_failed`; the confirming walk's exit 70 (no diagnostic there) is `probe_failed`; the hermetic tests set their directories' modes, so they pass under umask 002 (the whole crate's tests ran under umask 002).
  - **Tests:** 97 unit tests: the identity table row by row (every group case, root by id, explicit owners, `run_as` users), the sudo classification table, step markers, step H/C readers (GNU and BSD `stat`, `df -Pk`), the probe over `FakeTransport` (new `Reply::Steps`) for every §6.2 failure code, the fallbacks, timeouts and warnings, sessions; hermetic through `fake-ssh` (new `path` directive) with `fake-sudo` and `fake-wp` (`tests/support/fake-remote/`) and this machine's `sh`/`id`/`stat`/`readlink` (the BSD retry on macOS; links through `..`, loops, a component named `-`). E2E `tests/probe_e2e.rs` (15 tests, CI step `Probe E2E`): every case listed above, plus missing tables, a path without WordPress, a missing `wp_cli` and `zshy`/`tcshy`/`dashy`, a `plugins` dir replaced by a link to deploy's home and a linked `wp-content` behind root's `stat` (both refused before WordPress loads, with control runs proving the wp-config.php mark works), and a root-owned release link (`/var/www/<current> -> single`) followed; a root-owned link into ftpuser's home, whose `public_html` the site swapped for a link to `single`, refused before WordPress loads; a 0750 plugins dir read through root's `stat`. Unit tests only: the session's refusal of unbound targets, sudo-rs's messages (captured samples), the owner change between root's `stat` and the identity's walk (the swap window is not raced in E2E); hermetic: a release link of the login user followed and the same link in a world-writable directory refused; the hostile config test has a control run proving the config and package run outside the hermetic shape. Ran on macOS (OpenSSH 10.3p1) against the harness.
  - **Known limits:** root's `stat` fallback is GNU/busybox only (a BSD server whose login user cannot reach the site fails as `probe_failed`);  reads are retried by P5.1's runner (`Retries::READS`) where a command opts in; sudo-rs is verified from captured messages only (no harness target); a sudo refusal hidden by more than 1 MiB of login stderr noise is `probe_failed`, not classified; "`chgrp` only when the post-install check finds offenders" is P6.3's to verify (the probe reports `CheckAfter` for `ftpuser`).
- **Depends:** P4.1, P3.3 · **Parallel:** P1.4, P1.5, P3.4

#### P4.3 — cli: `site test`, `server test`, probe on `site add` ✅ (2026-10-13)
- **Goal:** diagnose a site in one command.
- **Changes:** `commands/{site,server}.rs`, probe renderer, `--trust-new-host-key`, `--no-test`; `SKILL.md`.
- **Tests:** hermetic CLI (success, each failure, `--json`, save-anyway prompt); gated E2E.
- **Result (rev 18):** `apvm server test <ID>…` logs in and reads the login user, its groups and tools (new library `wp::probe::probe_server`, the login part of step H; 60 s plus the connect timeout of the server and each jump host, audit); `apvm site test` probes the selected sites (§6.2, `Session::open`), `-j` at a time and 4 per server (`ServerLimits` shared by one transport per server, connections shared in `~/.apvm/ssh-mux`, or `/tmp/apvm-mux-<uid>` when that path is too long); `server add` / `site add` check the record (and its groups) against the inventory first, so refused input or a read-only inventory never connects, then test, print the report, and save (or ask, see revision 18). Files: `commands/remote.rs` (`Remote` trait, `SshRemote`, `bounded` concurrency without new dependencies, `save_anyway`), `remote/{check,notices,remedy,render}.rs`; `inventory.rs` (`Failure::TestFailed`: the report, `--json` included, is printed first, so only `Error: N of M sites failed the test` / `<kind> '<id>' failed its test (<code>)` follows; `Terminal`, an owned console for `async` commands); `main.rs` (the control directory). Output: one block per record (`✓ connected` / `✓ ready` + label rows: login, groups, plugins dir `owner:group mode`, runs as, new files, WP-CLI, WordPress, site URL, writable, free space, file mods; then `warn` lines: probe warnings, PHP notices), or `✗ <code>: <message>` + one remedy per line; host key lines before either; `N of M sites ready; K failed.` for several. `--json`: `{"schema":1,"ok","servers":[{"server","destination","ok","host_keys":{"recorded","not_saved","refused_certificate"},"login"|null,"error":{"code","message","problems","remedies"}|null}]}`, and for sites `{"schema":1,"ok","warnings","sites":[{"site","server","destination","ok","host_keys","probe":{"login","plugins_dir","identity":{"switch","runs_as","uid","creation","owner","group"},"wp_cli","wordpress","capabilities","warnings","php_notices"}|null,"error"|null}]}`. Exit 0 when every test passed, 1 otherwise (and for unknown ids, an invalid inventory, a refused save), 2 for argument errors. No new error code: failures keep the library's (§4.5).
  - **Tests:** 3 library unit tests (`probe_server` over `FakeTransport`, its checks being the start of step H). 57 CLI unit tests: the remedies of every class from real stderr samples and of every probe failure (16), host key notice recording (4), summaries (4), bounded concurrency, save-anyway (yes, no, no terminal, a failed prompt), the text and `--json` reports (17), and whole commands over a fake `Remote` (16: the test before saving and nothing connected for refused input, `--no-test`, `--trust-new-host-key`, save-anyway with groups, test order, failures, one JSON document even on failure, target locations, `-j` bounds). Hermetic through `fake-ssh`/`fake-sudo`/`fake-wp` (`tests/cli_remote.rs`, 10): every ssh failure class with its code and remedy, a new host key refused then recorded with the flag, server and site tests end to end (text and `--json`, WP-CLI's hermetic shape in the fake's log), `not_wordpress` and `sudo_password_required` with their remedies and the same-install warning, `add` saving or refusing without a terminal, and the CLI's control directory (`~/.apvm/ssh-mux`, `0700`). Gated E2E (`tests/cli_remote_e2e.rs`, 5; CI step "CLI connection tests E2E"): `deploy` and `plain` logins, `single` (`sudo -u www-data -g www-data`) and `ftpsite` (`sudo -u ftpuser -g www-data`, read by root), `plain`'s missing sudoers rule, an unknown host key refused then recorded, `site add` of `multi` (multisite) saved and of a path without WordPress refused; passed against the harness (macOS, OpenSSH 10.3p1). A manual run showed shared connections through the CLI (two masters, gone after their 15 s idle). Changed tests: the existing `add` invocations that must reach the save (a saved record, exact output, the inventory lock's wait) now pass `--no-test` (13 CLI integration and 4 unit invocations; `add` now connects by default, §5.2), and the flag-enumeration tests list `no-test` and `trust-new-host-key` as not settings.
  - **Known limits:** concurrency is the library's `fan_out` (P5.1); **decision (2026-11-30): `site test` keeps no read retries**: it is a diagnostic, and a dead host would take about 49 s (3 × 15 s connect + 1 s + 3 s) instead of 15 s; host key notices are recorded by a CLI transport wrapper (P5.4 needs the same for Node: move it to the library then); the probe's `timeout` is the site's `command_timeout_secs` (default 300 s) per step; a shared connection is started before it (connect timeout plus a margin), a call that does not share one (jump hosts, `--no-multiplex`, Windows) connects within it; `edit` never re-tests (run `test`).
  - **Audit (rev 18, 2026-10-13; no high or medium finding):** fixed (low): **a host named `revoked…`** whose key changed got the revoked-key remedy: `changed_key` took any line holding "revoked" for a revocation; now only the classifier's two phrases (` was revoked and you have requested strict checking`, ` revoked by file `) do (test `a_host_named_revoked_whose_key_changed_gets_the_removal`, the name and the `CheckHostIP` forms; fails with the old check); **`server test`'s timeout** was 60 s for the whole call, the connection included when it is not shared: with `--no-multiplex --connect-timeout 70` to an unroutable address the test ended as `timeout` at 61 s, remedy "try again", where ssh would have given `ssh_timeout` at 70 s; now `remote::server_test_timeout` = 60 s + connect timeout × (1 + jump hosts) (re-run: `ssh_timeout` at 70 s; unit test of the sum); the duplicated failed-tests summary of `server.rs`/`site.rs` is one `remote::failed_tests`. New E2E test `shared_connections_report_the_new_key_and_carry_every_probe` (multiplexing on, as the CLI's default; the other E2E tests turn it off): `site test -g qa --trust-new-host-key --json` reports the key the master's starter recorded once, both sites ready, `~/.apvm/ssh-mux` `0700` with a socket, then strict checking passes. Docs: `site edit` "never connects" (SKILL.md, references, README), the `timeout` row. Checked and kept: remedies paste only shell-safe text (ids by the inventory's rules; a known_hosts path by `ssh_path`'s `[A-Za-z0-9._/\:+-]`, `~/` first, left unquoted so `~` expands; ssh's name in single quotes, refused when it holds one; a `\` path never reaches ssh on Unix); remote text in reports is escaped by the library (`printable`, the facts' allowlists); the control directory and its `/tmp/apvm-mux-<uid>` fallback (`prepare_dir`: no link, this user's, `0700`-like, ancestors root's or this user's and sticky when shared, P3.4) and a master's tag (the whole file, so `--trust-new-host-key` never rides a strict master or the reverse); one JSON document on every path (`TestFailed` is `reported`); the prompt on a pty (`y` saves with a warning, `^D`/`n` saves nothing, typeahead during the probe kept: no ssh child reads the terminal), without a terminal (`None`), a failed prompt (`Prompt`); Ctrl-C (no handler: the process ends before saving; masters end after their 15 s); a broken stdout (best-effort writes); concurrency (`bounded` polls only its own futures on one thread, slots are per server id and waited before a call's timeout; 8 sites on one server with `-j 32` passed); the save re-checks the record under the lock (a concurrent add of the same id is refused; settings changed elsewhere during the test are not re-tested, as for any edit). Known, not changed: a test within 15 s of another rides its master, so a key changed in known_hosts meanwhile is not re-checked (OpenSSH's own multiplexing behavior); the unknown-key remedy names no fingerprint command (`ssh-keyscan` cannot follow jump hosts or ssh_config aliases); `ssh-keygen -R` without `-f` edits `~/.ssh/known_hosts` only, while apvm also reads `known_hosts2`; `SshTransport::multiplexing()` (why sharing is off) is not shown by the CLI.
- **Depends:** P4.2, P2.2 · **Parallel:** P5.1, P6.1

#### P4.4 — lib: `wp_user` inventory field ✅ (implemented 2026-11-30)
- **Goal:** store, validate and resolve `wp_user` (§6.16, §7).
- **Result:** `apvm_sites::WpUser { None, Named(String) }` (exported); `Site::wp_user` and `ResolvedSite::wp_user: Option<WpUser>` (no built-in: unset = picked by the probe, P4.5). Serde by hand: `false` ↔ `None`, a string ↔ `Named` (`"false"` is a login); refused when read, as `inventory_invalid` parse errors with line and column: `true`, numbers (a whole number adds `; quote it: "7"`), lists, objects; `null` = unset. `allowlist::wp_user` (§7 row) checked at `sites[i].wp_user`: any leading or trailing Unicode whitespace is refused (WordPress trims and normalizes names on lookup, so it is never meaningful; refused rather than stored ambiguously); a leading `-` is defense in depth (`--user=<v>` is one token). `ResolvedSite::wp_user` is always serialized (`null` when unset, like `url`), so `site show --json`'s `effective` gained `"wp_user": false | "<name>" | null` (render.rs doc, `references/sites.md`). No inventory `version` bump.
- **Tests:** serde round trips (`false`, login, email, `"7"`, `"false"`, non-ASCII) and every refused JSON type; the allowlist table (100/101 characters, `-`, whitespace, controls, Cf/Zl/Zp); validation messages and document locations; `Inventory` round trip, parse-error positions, a refused update changing nothing; resolution carrying unset / `false` / a login (and its JSON); random-change test covers the field.
- **Depends:** P1 · **Parallel:** P4.7, P5.1, P6.1

#### P4.5 — lib: resolve and pass the WordPress user ✅ (implemented 2026-11-30)
- **Goal:** step W reports the user (§6.16); lifecycle commands carry `--user=<ID>`.
- **Result:** Step 0 checks `tests/e2e/sites/checks/wpuser.sh` (group `wpuser`, results in §3.6). `SITE_FACTS` prints `wp_user` as its 12th key (`snippets::WP_USER_KEYS`, test-only like `SITE_FACTS_KEYS`; nested arrays via `array_combine`, so the key-count tests still see top-level keys only). `wp::{WpUserFacts, WpUserRef}` (`SiteFacts::wp_user`; strict: IDs `u64`, `pick` ≠ 0, logins ≤ 60 characters by the free-text rule, else `None` (`null`, or a rule break: shown `#<id>`), no login without a user, `current_eligible` only with a current user). `wp::probe::{ResolvedWpUser { id: NonZeroU64, login, source }, WpUserSource::{Picked, Configured}, WpUserRefusal}`; `SiteProbe::wp_user`, `SiteProbe::wp_user_off()` (`wp_user: false`). Step W adds `--user=<wp_user>` (an argument after the snippet) when the site names one; WP-CLI's `Error: Invalid user ID, email or login:` → `wp_user_invalid`; a configured user not eligible → `wp_user_invalid` naming the three capabilities (single site; the snippet reports eligibility, not which capability is missing) or "not a super admin" (multisite); a configured user with `current: 0` → `probe_failed`; unset with no pick → `ProbeWarning::WpUserMissing` (code `wp_user_missing`). A failed user check stops the probe before step C. `WpCli::user`/`WpSite::user` render `--user=<id>` (unquoted digits, `Word::number`) right after `--url`. `Session` adds the user to every `CommandKind::is_mutation()` (activate, deactivate, install, uninstall, reset, delete; `run` and `run_on` alike), refuses them with `Error::WpUserMissing` (`wp_user_missing`, nothing runs) when there is none and `wp_user` is not `false`; reads (`requires_plugins` included), `cli version` and the boot check never carry one. New codes `wp_user_missing`, `wp_user_invalid`. `fake-wp`: `--user` anywhere, a `users` state file (default `1 admin 1`), appends `wp_user` to `facts.json`. The four `site-facts-*.json` fixtures were recaptured (only `wp_user` added), five `site-facts-wp-user-*.json` added (audit: `multisite-case-mismatch`, `invisible-login`).
- **Tests:** parser table (every field, refusal and shape); probe over `FakeTransport` for each §6.16 row; hermetic (`fake-wp`) picked/configured/unknown/not eligible/missing; `--user` goldens per identity; session: changes carry `--user=<id>` (configured by ID, never the name), reads do not, refused without a user (nothing runs), `false` runs without; E2E `the_wordpress_user_is_picked_configured_or_refused` (`probe_e2e.rs`) and the Step 0 checks.
- **For later phases:** P4.6 renders `SiteProbe::wp_user` / `WpUserMissing` / `wp_user_invalid`; P6.2 gets the refusal from `Session` (map `wp_user_missing` to `blocked`); P9.1 (`wp run`) builds its own base and adds `--user` unless the arguments carry one (`WpSite::user`, warning when `wp_user` is `None` and not `wp_user_off()`).
- **Depends:** P4.2, P4.4 · **Parallel:** P4.7, P5.1, P6.1

#### P4.6 — cli: `--wp-user`, `--no-wp-user`, the user in `site test` ✅ (implemented 2026-11-30)
- **Goal:** set and see the user from the CLI.
- **Result:** `site/fields.rs`: `Field::WpUser` (`--unset wp-user`, location `wp_user`, reported after `timeout`), `Setting::WpUser(WpUser)` (`--no-wp-user` is `WpUser::None` and names itself in conflicts; a name is kept as typed, so `--wp-user false` is the login `false`; `--wp-user ""` gets `to clear it: --unset wp-user`). `site.rs`: `--wp-user <LOGIN|EMAIL|ID>` conflicts with `--no-wp-user` (exit 2). `site/render.rs`: `list` column `WP USER`, `show` row `wp user` (the name, `none` for `false`, `picked`/`built-in` when unset). `remote/check.rs`: `SiteSummary::wp_user: Option<WpUserSummary {id, login, source}>` (`--json` `probe.wp_user`, `source` `picked`|`configured`) and `wp_user_off` (text only). `remote/render.rs`: row `WordPress user` (`admin (#1, picked)`, `ops (#7, wp_user)`, `#7 (…)` without a login, `none (wp_user: false)`, `none`); warnings print their remedies under them. `remote/remedy.rs`: `wp_user_invalid` (name another, or `--unset wp-user` / leave it out on `add`), `wp_user_missing` (as a warning and as the session's error: `site edit --wp-user …` or `--no-wp-user`, always `site edit`). Docs: `SKILL.md`, `references/sites.md`, `crates/cli/README.md`, CLAUDE.md's flag list.
- **Tests:** fields (store/read/clear, flag naming, empty remedy); clap conflicts; add/edit/unset round trips (`false` as a login, `"7"`, `--no-wp-user`, `--unset`); refused and empty values naming `--wp-user`; `list`/`show` text; `refused_site()` has a refused `wp_user`; the flag-enumeration tests map `--no-wp-user` to `wp-user`; remedies (existing/adding, warning/error); render (every user form, warning + remedies, `--json`); `site test` over the fake `Remote` (none, configured, missing: exit 0; invalid: exit 1, remedies, `--json`); hermetic `fake-wp` test (picked, configured with `--user=ops`, `false`, missing, invalid). Changed tests: the `site test` label column widened to `WordPress user` and `list` gained `WP USER` (exact-output assertions in `remote/tests.rs`, `site/render.rs`, `site/tests.rs`, `cli_remote.rs`, `cli_remote_e2e.rs`, `cli_inventory.rs`).
- **Depends:** P2.2, P4.3, P4.5 · **Parallel:** P4.7, P5.x, P6.1

#### P4.7 — napi: `wpUser` on `SiteInventory` ✅ (implemented 2026-11-30)
- **Goal:** the field from Node (§6.16).
- **Result:** `JsSite::wp_user: Option<Either<String, bool>>`, declared `wpUser?: string | false` (input and output, so `sites()` → `upsertSite()` round-trips it). `sites_input` reads it: a string is `Named`, `false` is `None`, `null`/`undefined` unset; `true`, numbers (a whole one up to `Number.MAX_SAFE_INTEGER` adds `; quote it: "7"`; non-finite ones are shown as `Infinity`) and other types are `InvalidArg` naming `upsertSite(): \`wpUser\``. Names are checked by the library allowlist on insert (`wp_user` in the message). `JsSite` lost `PartialEq` (`Either` has none; tests compare `Debug`). README: a `wpUser` bullet.
- **Depends:** P2.4, P4.4 · **Parallel:** P4.5, P4.6

### P5 — Read path

#### P5.1 — lib: fan-out runner, events, log reporter (+ cli renderer) ✅ (implemented 2026-11-30)
- **Goal:** bounded parallel site work with observable progress.
- **Result:** `ops/runner.rs`: `fan_out(tasks, jobs)` (input order kept, starts in input order, tasks taken only when a slot is free; no task spawned, so the caller's `ProcessScope` covers every site and dropping the run drops its sites) and `Runner::new(jobs).with_retries(Retries)` → `run(&sites, &dyn SiteReporter, |site| work) -> Vec<SiteRun { site, attempts, outcome }>` (inventory order; the run future is `Send` when the work is). `Retries::NONE` (default; mutations) / `Retries::READS` (1 s, 3 s) retry only `ssh_unreachable`, `ssh_timeout`, `ssh_connection_lost` (`is_retryable`). `DEFAULT_JOBS` 4, `MAX_JOBS` 32, `jobs(n)` validates for napi (`invalid_input` at `jobs`). `progress.rs`: `#[non_exhaustive] SiteEvent` (`RunStarted{sites}`, `SiteStarted`, `SiteStep{step}`, `SiteRetrying{code,attempt,attempts,delay}`, `Command{CommandEvent}` (`exit: remote::Exit`, stdout/stderr at most 4 KiB after decoding, `CappedText`), `SiteWarning`, `SiteFinished{SiteOutcome}`, `RunFinished{done,failed}`), `SiteReporter: Send + Sync`, `NullReporter`, `ClosureReporter`, `Fanout`; `LogFileReporter::create(dir, operation)` → `<dir>/<YYYY-MM-DDTHH-MM-SSZ>-<operation>[-n].log` (`0600`, `create_new`, new dirs `0700`; Unix: an existing dir must be the user's and not group/other-writable unless sticky, else `PermissionDenied`), one RFC 3339 line per event, remote text escaped; keeps the newest 50 run-log-named regular files (by name), never the current one, touches nothing else; `finish()` returns the first write error (io errors, not a `Code`). CLI: `commands/wp/render.rs` `ProgressRenderer` (`Mode::choose`: live `MultiProgress` total bar + one spinner per running site on a TTY, plain `site: …` lines without one or with `RUST_LOG`, off when quiet; progress only, no warnings/output; each `RunStarted` starts afresh; text escaped with the library's now-public `printable`), marked `expect(dead_code)` until P5.2 uses it. Converged: `site test`/`server test` use `fan_out` (the CLI's `bounded` and its 3 tests moved to the library), `MAX_JOBS`/`DEFAULT_JOBS` come from the runner, and `commands/inventory.rs` `name_target_flags(error, positional)` (`TARGET_FLAGS`, sharing `name_flags`' renaming) replaces `site.rs`'s own mapping; it drops the index (`--site`, not `--site[1]`), as `site test` already did.
- **Left to later phases:** no command emits `SiteStep`/`Command`/`SiteWarning` yet (P5.2, P6.2); `site test` keeps no retries (decision, see P4.3) and no live progress; the CLI log path (`~/.apvm/logs/sites`, `layout::SITES_LOG_DIR`) is wired by P5.2.
- **Depends:** P4.2 · **Parallel:** P4.3, P6.1

#### P5.2 — lib + cli: `apvm wp list` ✅ (implemented 2026-11-30)
- **Goal:** what is on which site, with variants.
- **Result:** `ops::list::{list, list_site, ListFilter (slugs by `PluginList::find`, `with_project`, exact `with_status`), SiteListing, ListedPlugin, ListedVariant {detected, label}, ListWarning}`: per site probe → `wp plugin list` (a `Command` event) → one `Steps` script of marker checks as the identity, each `env -u BASH_ENV -u ENV -u CDPATH sh -c '<MARKER_CHECK>' sh <needle> <file>` (refuses a non-regular file before `grep -F -q --` opens it: a FIFO/device never blocks; busybox grep has no `-D skip`), `marker_answer`: 0 found, 3 absent (grep's 1 remapped, as `sudo -n` refusals also exit 1), anything else `Unreadable` → the variant is `Unknown` plus `ListWarning::UnreadableMarkers { slug, reason }` (`exit N: <first stderr line>`, escaped, cut), never a guess (audit F1–F3); `SiteStep`s `probing`/`reading plugins`/`checking variants`, `SiteWarning`s; `list` runs `Retries::READS`. `ops/variants.rs`: `marker_statements`, `site_variant` (reuses `package::rules::detect_variant`, now `pub(crate)`), `unknown_label` (common stem to the last `-` + `?`: `pro-?`); markers only for a folder plugin in its slug's folder (else `pro-?`); a regular row apvm cannot name by a slug whose folder/`<name>.php` is a marked variant slug is `pro-?` too (audit F4). `remote` re-exports `Statement`/`Word` crate-wide. Marker output that cannot be split is `probe_failed` (`ProbeFailure::Unreadable`, step `variant markers`). CLI `commands/wp/{mod,args,list}.rs`: `TargetArgs` (clap group, exit 2 without one), shared `jobs_parser` (moved from `site.rs`), `<SLUG>…` checked as typed, `--project` (conflicts with slugs), `--status`, `--json`, `-j`; hints from `ProjectRegistry::with_known_projects()` (no config/GitHub); `SshRemote::transport` now public (strict host keys); `Failure::SitesFailed` (report printed, exit 1); the run log `~/.apvm/logs/sites/<time>-list.log` (a log that cannot be written is a warning); `ProgressRenderer` in use (its `expect(dead_code)` removed). `fake-wp` gained `plugin list` (`plugins.json`).
- **Decisions:** no `SiteManager` yet (P6.2 owns `manager.rs`): `list(sites, jobs, transports, hints, filter, reporter)` is the API until then; `--json` `variant` is the name or the `?` label (ids never hold `?`), `null` without variants, plus `variant_known` (bool, `null` without variants); failed-site lines say `diagnose: apvm site test <id>` for `ssh_*`/`sudo_*`/probe codes and `diagnose: see the run log <path>` otherwise, including the marker checks' `probe_failed` (routed by step, `ops::list::is_marker_failure`: the code stays `probe_failed`, so the stable code set is unchanged), instead of remedies (those name `--trust-new-host-key`, which `wp list` lacks).
- **Tests:** 11 lib (`ops::list`: order and variants, pro-de/pro-en/pro-?/ambiguous, checks that cannot tell (unknown + warning, sudo refused, escaped excerpt), the warning event, rows apvm cannot name, filters with no needless marker call, unknown project, single-file pro, notices/unnamed/events, unreadable list and markers (`is_marker_failure`), 3 sites with one unreachable after 2 retries on a paused clock) + 5 `ops::variants` (incl. `marker_answer` and the real check script on FIFO/device/dir/missing/dangling files) + 1 `hints` (markers share one file); CLI 12 unit (args, filter, text/JSON reports incl. `variant_known`, diagnosis routing, escaping, exit); hermetic `cli_remote.rs` 4 (real core hints: free/pro-de/pro-en/pro-?, an unreachable site exit 1 with the others shown, run log `0600` with retries, `--json`, filters, refusals before connecting, a FIFO and an unreadable license under a 10 s timeout); E2E `cli_remote_e2e.rs` `wp_list_reads_a_single_site_and_a_multisite`.
- **Depends:** P5.1, P1.4, P2.3 · **Parallel:** P6.1, P8.1

#### P5.3 — lib + cli: `apvm wp status | is-installed | is-active` ✅ (implemented 2026-11-30)
- **Goal:** answer "is it installed/active, which version/variant?" for humans and scripts (§6.15).
- **Result:** `ops::status`: pure `ExpectedState` (§6.15 table, `is_met_by`), `Expectations { state, version, variant }` (`#[non_exhaustive]`, builder; `check`: version non-empty ≤ 64 bytes without control characters, variant declared by some project (known ones named), `absent` + version/variant refused), `evaluate(&Observed) -> Check` (`Met` / `NotMet(Vec<Mismatch>)` every mismatch listed / `Undetermined(Unknown)`; a mismatch wins over `pro-?`), `Verdict` (`Ord`: worst = max; exit 0/1/3), `check_query`, `status`/`status_site` (per site: `list`'s read (`list::read_site` + `SiteRead::describe`, split out of `list_site`), the planner's per-site expansion and lookup (`plan::select`/`observe`, now `pub(crate)`), a `REGULAR_PLUGINS` read only when a slug is `Shadowed`), `StatusReport`/`SiteStatusRun` (a failed site is undetermined). `SiteManager::status(targets, Query, reporter)`. New code `expectation_not_met`. CLI `commands/wp/status.rs`: `status` (shared `PluginArgs` in `args.rs`: exactly one of `<SLUG>…`/`--project`/`--all [--exclude]`; `--version` needs `disable_version_flag` because of `propagate_version`), `is-installed`, `is-active [--network]`, `--quiet` (conflicts with `--json`; no output, progress or warnings); `Failure::Unmet { exit, quiet }` and `main.rs` `exit_status` (exit 1/3; quiet prints nothing); run logs `<time>-{status,is-installed,is-active}.log`; `list.rs`'s `start_log(dir, operation)`, `finish_log`, `diagnosis` shared.
- **Decisions:** `--project` with nothing installed shows every project slug `absent` (an empty selection never meets an expectation); `--all` with no plugin has no rows (met); a plain query exits 3 when a row or site could not be read; failed sites of `--project`/`--all` are one row (plugin `—`/`null`); text `CHECK` column only for assertions or when a row is undetermined; `--json` `{schema, verdict, ok, rows: [{site, plugin, status ("absent"|status|null), version, variant, variant_known, file, check (null for a told plain row), code, message}], sites: [{site, ok, attempts, warnings, error?}], warnings, log}`; `--ownership`: P6.3 (lib) + P7.4 (cli), napi P7.5 (`Expectations` is `#[non_exhaustive]`). Audit fixes: `--all` + assertion shows unselectable plugins as undetermined rows (`SiteStatus::unselected`, `plan::pick_for_all`); refusals exit 2 (`Failure::Refused`); `--exclude` `requires = "all"`; `--quiet` skips the update notice (`update_check_eligible`).
- **Tests:** 16 lib (`ops::status`: expectation table, undetermined plugin, version, variant incl. `pro-?`, mismatch precedence and texts, verdict precedence incl. failed site, input checks, sites over `FakeTransport`: absent rows, no needless markers, variants, project expansion, `--all`, shadowed via `REGULAR_PLUGINS`, unreadable list, `SiteManager::status` with an unreachable site); CLI 11 unit (`wp::status`: args, `--expect` mapping, shortcuts, clap refusals, refused slugs, text/JSON reports, exit precedence) + `main` `exit_status`; hermetic `cli_remote.rs` 4 (0/1/3 incl. `pro-?` and an unreachable site, `--json`, `--quiet` prints nothing, run-log names, refusals before connecting); E2E `cli_remote_e2e.rs` `wp_is_active_answers_for_active_inactive_and_absent_plugins` (activates Hello Dolly on `ftpsite`, deactivated on drop).
- **Depends:** P5.2 · **Parallel:** P6.1, P8.1

#### P5.4 — napi: `SiteManager` (create, probe, listPlugins, status, isInstalled, isActive) + `apvm.sites()` ✅ (implemented 2026-11-30)
- **Goal:** the read path from Node.
- **Result:** library (additive): `SiteManager::probe(&Targets, reporter) -> Result<ProbeReport>` (never retried, as `site test`) and `SiteManager::list(&Targets, &ListFilter, reporter) -> Result<ListReport>` (`Retries::READS`) in `manager/reads.rs`; `SitesReport<T> { sites: Vec<SiteResult<T> { site, attempts, outcome }>, warnings }` + `ok()`. napi: `sites.rs` (`SiteManager.create(options?)` with `ProjectRegistry::with_known_projects()` hints, `apvm.sites(options?)` with the instance's; options `{ inventory?: SiteInventory | string, controlDir? (default ~/.apvm/ssh-mux), jobs? (1–32, `runner::jobs`), logDir? (default none) }` read strictly, the inventory copied; `probe`, `listPlugins`, `status`, `isInstalled`, `isActive` are sync fns returning `spawn_future_with_callback` promises under `CallGuard`), `sites_query.rs` (`JsTargets`, `JsListFilter`, `JsPluginSelection` (exactly one of `slugs`/`project`/`all`), `JsStatusOptions`, `JsIsActiveOptions`, string enums `JsPluginStatus`, `JsExpectedState`), `sites_report.rs` (`JsProbeReport` (the CLI's `site test` probe in camelCase, `wpUser` `{ id, login, source }` | `null`), `JsListReport` (`variant`, `variantKnown`), `JsStatusReport` (`verdict`, `ok`, rows as the CLI's `--json`, failed sites as undetermined rows); nullable fields always present), `sites_progress.rs` (`JsSiteEvent { type, … }`, `JsSiteReporter`). Refused input (targets, query via `check_query`) rejects `InvalidArg` before a run log starts; `isInstalled`/`isActive`: met → `true`, not met → `false`, undetermined → `Undetermined` (message: the cause, `probe()` to diagnose, the run log). A log that cannot be started or finished is a report warning.
- **Deviations:** `status()`'s `ownership` option is left to P7.5 (P5.3 decision); a `SiteInventory` passed to `create` is copied (later edits need a new manager); Node trusts no new host key, so the CLI's host-key notice wrapper did not move to the library.
- **Tests:** 5 lib (`manager::reads`: order and failures, probe never retried vs list retries, filters, bad targets, futures `Send`); 22 napi unit (events, reports, `answer`/`undetermined`, jobs, directories, run logs, selection, slugs, statuses); `__tests__/sites.test.ts` 9 (hermetic `fake-ssh`/`fake-sudo`/`fake-wp`, skipped on Windows: probe with `wpUser` picked/configured/`null`, events, `0600` log; variants with apvm hints and via `apvm.sites()`; filters; status rows and verdicts; `isActive`/`isInstalled` incl. `Undetermined`; 15 `InvalidArg` refusals reaching nothing and writing no log; strict `create` options).
- **Depends:** P5.3, P2.4 · **Parallel:** P6.x

### P6 — Lifecycle engine (lib)

#### P6.1 — Planner ✅ (implemented 2026-11-30)
- **Goal:** §6.3, §6.7 (policies) and §6.9 as pure functions.
- **Result:** `ops::plan::{plan, BatchPlan<Unbound|Bound>, PlannedSource}` and `ops::model` (`OperationRequest` per §8.1, `PluginSelection`, `Activation`, `IfInstalled`, `PackageSource::{Zip, Build}`, `PlanOptions { allow_file_mods }`, `SiteInput`, `PlanFacts`, `SiteVariant`, `SitePlan { items, steps, warnings, pending_reads }`, `PendingReads`, `PlanItem`, `Now`, `Disposition`, `BlockReason`/`SkipReason`, `Step { item, phase, action, verify, guards }`, `Action`, `Verify`, `Phase`, `Cause`, `OwnCheck`, `PlanNote`, `PlanWarning`); private `ops/{order,variants,version}.rs` (`version.rs`: exact port of php-src 8.4.28 `version_compare` and WordPress's `is_php_version_compatible`/`is_wp_version_compatible`, cross-checked on 261 024 pairs against PHP 8.4.26). Pure. New codes: `variant_conflict`, `file_mods_disallowed`, `multisite_unsupported`, `undetermined`, `not_installed`, `already_installed`, `unmanaged_plugin`, `dependency_cycle` (§4.5); `--network` on a single site is `invalid_input` for every item. 96 unit tests (`ops::{plan,order,variants,version}`: 72, 11, 7, 6; P5.1's `ops::runner` tests not counted) + 2 doctests (one `compile_fail`: an unbound plan cannot be applied).
  - **Decisions:** activations that *restore* (reinstall or `reset --activate` of an active plugin) never switch a sibling (note `SiblingStaysActive`); `reset --activate` of an inactive plugin is a requested activation (switches unless `keep_siblings`, a field added to `OperationRequest::Reset`); the sibling-conflict rule counts items that still activate and targets already active that stay so (no-op `activate`; an active plugin replaced, or skipped / refused as already installed, by `install --activate`), and needs one requested activation among them; a switch whose sibling is undetermined blocks its item (`Undetermined::Sibling`); a removal next to an undetermined data-sharing sibling gets `SharedDataUnknown` (and asks for `REGULAR_PLUGINS` when shadowed); a switch is in `Phase::Activate`, right before its activation, when that is not its item's first step (install, reinstall, `reset --activate`; §6.3 exception); `MissingDependency` counts plugins the batch deactivates as gone; `VariantReplaced` carries the package version (a build's from `bind`); identical sources (same zip SHA-256 / same build) are deduplicated with `DuplicateSource`, different sources of one slug are `variant_conflict` on every site; any family member's pass-1 deactivation (target or switch) guards other members' pass-2 steps that run an uninstall routine (uninstall, reset, reinstall; never `delete`) (`Step::guards`); a must-use/drop-in name is `unmanaged_plugin` only after the `REGULAR_PLUGINS` read, else `undetermined` (`Shadowed`); multisite blocks every mutating item (an `ownership` check without `--fix` runs).
  - **For P6.2/P6.3/P8.2:** plan → while `!BatchPlan::is_complete()`: read each site's `pending_reads` (`requires_plugins` per slug into `SiteInput::requires`, an empty list when it requires nothing; `REGULAR_PLUGINS` into `SiteInput::regular`) → plan again (reads only grow, so it ends; at most 3 passes); a site whose read fails is marked failed (preflight, §4.4) and dropped from the inputs before planning again, never given `[]` or a guessed list (a typed "read failed" input was rejected: it is a preflight failure like a failed `plugin list`, and sites plan independently, so dropping one changes no other plan); `bind` refuses an incomplete plan; `bind(built)` matches each built package to a pending source of its slug and declared variant and re-finishes plans (activation order, cycles, requirement warnings from headers); steps run in `SitePlan::steps` order, a failed step stops its item and blocks steps that list it in `guards`; `Verify` is each step's predicate; `Own` steps are emitted regardless of the site's `ownership` policy (P6.3 applies it); staging must happen before the first step (a reinstall uninstalls before its install); `wp_user_missing` blocking is P6.2's.
- **Depends:** P4.1, P1.5 · **Parallel:** P4.3, P5.x

#### P6.2 — Executor, verification, report, `SiteManager::plan/apply` ✅ (implemented 2026-11-30)
- **Goal:** run plans with verification and honest outcomes.
- **Result:** `manager.rs`: `SiteManager::new(inventory, hints, SessionOptions::new(SshOptions).with_jobs(n))` (one `SshTransport` per server, made on first use; a crate-private `Transports` seam for tests), `plan(request, PlanOptions, &Targets, &dyn SiteReporter) -> Result<BatchPlan<Unbound>>` (deviation from §8.1: takes `PlanOptions` for `--allow-file-mods`): preflight via `Runner` with `Retries::READS` (probe + `plugin list`), then plan → read each site's `pending_reads` (`REGULAR_PLUGINS` first, then `Requires Plugins`; each read `Retries::READS`) → plan again until `is_complete()` (cap 4 passes; never reached); a failed probe or read puts the site in the new `BatchPlan::failed() -> &[SiteFailure]` (target order) and drops it from the inputs; finally `BatchPlan::block_unavailable` blocks what this build cannot run (`BlockReason::Unavailable`, `invalid_input`: any install item, P8.2; an item that is only ownership checks, P6.3), so a dry run shows it. `apply(BatchPlan<Bound>, reporter) -> Report`: sites without steps are reported from the plan with no connection; the others are re-resolved and re-probed (fresh `wp_user`) and run by the executor, never retried; a failed probe blocks the site's acting items with its code; preflight failures come last. `ops/apply.rs` (crate-private executor): per step in `SitePlan::steps` order: item already ended → skip; an earlier step in flight (`outcome_unknown`), a guard not done (the guard's code), drift (`verify::expect_before` against the last read: `state_drifted`), a failed read, or a command the session refused (`not_sent`: `wp_user_missing`, `invalid_input`; a missing nonce or an early timeout is in flight, §6.1 item 2) → the item stops: blocked if none of its steps ran, else failed (`stop_outcome`); command via `Session::run_on` (lifecycle: `--user=<ID>`), then a fresh `plugin list` (+ `REGULAR_PLUGINS` when the slug is shadowed/unreadable) → pure `decide`: expected state → done (warning `CommandComplained` on a non-zero exit or `Error:` lines; `ConnectionLost` after a lost connection), other state → failed (`wp_command_failed` when exit ≠ 0, else `verification_failed`) after a command that ran to its end, `unknown` (`outcome_unknown`, in flight) after a lost or timed-out one; a lost command is in flight even when done (§6.1 item 7: it may still run remotely; every later step of the site then stops); a step whose re-read still satisfies its precondition (`expect_before` holds for what was seen: a reset, later a replace over the same state) cannot be confirmed: `failed` (`wp_command_failed`) on a non-zero exit or `Error:` lines, `unknown` when lost; re-read failed or `Observed::Undetermined` → `unknown`; a command the session refused ran nothing (the item stops, see above). Boot check: pure `boot_verdict` (`health_check_failed`; not completed, its start not seen included → unknown, in flight: it loads every plugin, which may write); the site is re-read after it. An `Own` step inside a removal → done + `ItemWarning::OwnershipNotChecked`; `block_unavailable` re-blocks install / lone-check items before anything runs (plans not made by the manager). A done `Cause::Switch` deactivation followed by the item's failure lands in `ItemReport::switched_off` (no rollback); every verified command step lands in `ItemReport::steps_done` (`StepDone { step, command }`). `ops/events.rs` (`SiteCommands`): every command emits `SiteEvent::Command` — probe scripts (`probe`, through a recording transport), reads, pending reads, mutations, boot check — labelled with the plugin (`wp plugin uninstall akismet --skip-delete`); a call that started but did not end with a status emits one from `Error::exit` (crate) with the failure as stderr. Every step emits `SiteStep`; read retries `SiteRetrying` (`runner::retrying`, shared with `Runner`). `ops/verify.rs`: `Observed` (pub), `Expect`, `expect_before`, `expect_after` (`Installed` checks the package's main file and version). `ops/report.rs`: `Outcome` (`done|no-op|skipped|blocked|failed|unknown`, `is_success`), `ItemReport { slug, outcome, code, message, failure: StepFailure{step, command, exit_code, stderr, observed}, switched_off, steps_done: StepDone{step, command}, warnings: ItemWarning }`, `SiteReport { site, error: SiteError, items, files_changed }`, `Report { kind, sites }` (`ok()`, `files_changed()`), `SiteFailure`. `files_changed` = a file-changing command (`Action::changes_files`) was sent, whatever its outcome. Planner: `PlanFacts::wp_user_missing` (`PlanFacts::of(&SiteProbe)`, the only constructor from a probe: no `From<&SiteFacts>`), `PlanWarning::NoLoadSkipsOthers` (`PluginList::sharing_wp_cli_name`, P4.1's obligation), gate `BlockReason::WpUserMissing` for items with `Action::needs_wp_user` steps (an ownership check is not blocked). `Session::read_plugins` (crate) returns the run with the list. New codes `verification_failed`, `state_drifted`, `outcome_unknown`, `health_check_failed`. `fake-wp`: `plugins` state file, `plugin list|get|activate|deactivate|uninstall [--skip-delete]|delete`, `option get siteurl` (`boot-fails`). The probe's hermetic `Lab` is shared (`inventory()`, `ssh_options()`).
- **Tests:** `ops::apply` (decision tables; site runs over a stateful `FakeSite` transport with faults: deactivations verified before any uninstall, switch order, switch not undone after a failed activation/boot, a failed deactivation stops only its family's pass 2 (`failed`, `steps_done` listed), lost connection → done/unknown and the site's later steps stopped (also when done), a lost or complaining reset, a missing nonce or early timeout after a mutation → unknown and the site halted, a lone ownership check blocked, events for failed transports, complained-but-reached → done + warning, unexpected state with exit 0 → failed, drift before and mid-run, `--user=1` on mutations only, `wp_user_missing` planned and refused at apply, `files_changed`), `ops::verify`, `ops::report`, `manager` (unreachable site, failed `Requires Plugins`/`REGULAR_PLUGINS` read drops only that site and the others' plans are unchanged, shadowed plugin resolved by the regular read, apply across sites incl. a failed re-probe and drift, no contact for step-less sites, a dry run with an unavailable item, every preflight command reported, pending reads retried, futures `Send`), `ops::events`, hermetic `ops::apply::hermetic` (fake-ssh + fake-wp: switch end to end with the WordPress user on mutations only; uninstall + failed boot).
- **For later phases:** P6.3 replaces the `Action::Own` arm of `Executor::step` (now done with `ItemWarning::OwnershipNotChecked`, no command) and drops `Unavailable::OwnershipCheck`. P6.4 wraps `apply_site` (`manager.rs`) with the lock. P8.2 drops `Unavailable::Install` (blocked by `SiteManager::plan` and again by `Executor::block_unavailable`) and stages before the first step; `expect_after` already verifies installs. P7.2 prints `PlanWarning::NoLoadSkipsOthers`. **Open transport follow-up:** a lost or timed-out remote command is not bounded or killed on the server (`ssh -T`: killing the local ssh leaves the remote shell running); P6.2 reports it `unknown` and stops the site's later steps, but nothing yet stops the remote process (e.g. a remote `timeout`, or a process-group kill keyed by the nonce). P5.2 fills `SiteInput::variants` in `OpenSite::new` (empty now). P7.1 prints the OPcache note when `Report::files_changed()`. P5.4/P7.5 map `Report`.
- **Revision 20 follow-up:** a timed-out step still reports `unknown` and stops that site's mutations (the re-read can race a command still ending), but the server now ends it: the remote guard (§6.1 item 7) stops it on the closed channel, at most at timeout + 5 s on a dead connection.
- **Depends:** P6.1, P5.1, P4.5 · **Parallel:** P8.1

#### P6.3 — Ownership, group, group access ✅ (implemented 2026-11-30)
- **Goal:** §6.8 check + repair ladder.
- **Result:** `ops::ownership::{Expected (of the probe's `Reference`: `U:G`, dir bits `P & 2070`, file bits `P & 060`), Listing, Findings, Rung::{Group, Modes}, Repair, OwnershipReport}`; crate-private `ownership/{script,run}.rs`; `ItemReport::ownership`, `ItemWarning::OpenToOthers` (`o+w`, reported only), `ItemWarning::OwnershipUnsupported` (busybox `find`, before a removal), `ItemWarning::OwnershipNotChecked` now means policy `off` (only on `apvm wp ownership` items); new code `ownership_unfixable`; `Unavailable::OwnershipCheck` removed (lone checks run); `Executor::with_ownership(policy)` (from `site.ownership`, `manager.rs`); `Session::{transport, timeout}` and `SiteCommands::steps` (crate); `OwnerIds: Ord`.
  - **Check:** one `Steps` script as the identity, one statement per listing (owner `! -uid U`, group `-uid U ! -gid G`, dirs/files `! -perm -<bits>`, open `-perm -0002 ! -type l`; owner/group only before removals): a constant `sh -c` (`LIST`, data as positional parameters, like P5.2's marker check) runs `find "$t" … -print | sed -n -e 1,20p -e '$='` with `find`'s status captured through an fd (sed reads to the end, so no SIGPIPE). This replaces rev 14's "pipeline statement kind in `statement.rs`" obligation (accepted after the audit). Non-zero `find` or output of another shape = an offender, never clean; owner/group listings first try `find /dev/null` (exit 70 if `find` does not work) and `find /dev/null -uid 0 -gid 0` (exit 65 without `-uid`, BusyBox 1.37 verified): before a removal whose owner listing is unsupported and group listing clean or unsupported, the check is skipped (done + `OwnershipUnsupported`), elsewhere it fails closed with no commands and the advice to install GNU findutils; a check is a read (retried on transport failures); unsplittable output → `probe_failed`.
  - **Ladder** (pure `next_rung`, each rung at most once, re-check after each sent rung, both as the identity, never root): 1 `chgrp -R -h -- +G T` when every entry is `U`'s, the identity is `U` (or root) and not known outside `G` (`AtCreation`, `-g G`, or the login user's `id -G`); 2 `find T -type d|f -exec chmod g+… {} +` only for the kinds missing bits, when the identity owns everything (a root identity never repairs). Clean → done (repairs in `steps_done`); else `ownership_unfixable` (`blocked` before a removal that nothing of the item reached, else `failed`) with the listings and an administrator's commands (`OwnershipReport::commands`, typed and quoted, no prefix: `l=$(find T ! -type d -links +1 -print) && test -z "$l" && chown -R -P -h -- +U:+G T` for a foreign owner, else `chgrp`; then the `chmod`s; none when `find` cannot check) and the precaution (§6.8); a re-check that cannot be read after a repair → `unknown` (`outcome_unknown`, not in flight); a lost repair → `unknown`, in flight. Policies: `mirror` rungs 1+2, `mirror-root` the same (deprecated; its message says so), `check` and requests without `--fix` report only, `off` sends nothing. `RootCommand` is `stat` only (its `chown` and `stat -c %F` kinds were removed).
- **Tests:** unit (`ops::ownership`: statement goldens (numeric ids, `--`, every repair as the identity), listings parser (incl. exit 65), ladder table (16 rows: a foreign owner never gets a rung, `mirror-root` = `mirror`), policies, entries, administrator commands, messages (precaution, `mirror-root` note), ladder facts (a root identity never repairs); the gated `chown` through `sh` (a hardlink or a failed `find` stops it); hermetic `LIST` through this machine's `sh`/`find`/`sed`: kinds, 20 shown of 46, a missing tree, an unreadable subtree, a `find` without `-uid` (65) and a broken one (70), and busybox's own `find` where `busybox` is on `PATH`); CLI: `mirror-root` warned on add/edit/show and absent from the valid values; executor tests over `FakeSite` (clean + `o+w`, chgrp → chmod with re-checks, a foreign owner with the reviewed commands, no policy ever sends `-u root` or `chown`, a removal blocked by a foreign tree and failed after its deactivation ran, busybox skip before a removal only, every policy, unreadable/lost checks, a lost repair in flight, an unreadable re-check after a repair `unknown`); 3 hermetic (`fake-ssh`). E2E `tests/ownership_e2e.rs` (5, CI step "Ownership E2E"), as `deploy` (whose sudoers still grants root `chown`, to prove it unused; `loglinelen=0`): every test asserts sudo's log grew and every `USER=root` entry is `/usr/bin/stat`; every policy, with and without `--fix`, on a foreign tree with sentinel links and a root file: `ownership_unfixable`, nothing changed; `mirror-root` on `ftpsite`; a removal blocked; the `0022` `ftpuser` tree; the `--exec` relaxation install needs no repair. Changed tests (P6.2 placeholders this phase replaces): the lone-check blocked tests in `ops::plan`, `ops::apply`, `manager` (now planned and run), the uninstall test's `OwnershipNotChecked` assertion (now: the check runs before each removal); hermetic lab plugins get folders on disk and `find`, `sed`, `chgrp`, `chmod` in its tool list.
- **Known limits:** busybox `find` has no `-uid`/`-gid`: checks before removals are skipped (warned), others fail closed (`ownership_unfixable`, no commands); `allow_root` sites never repair; names with newlines count as two lines; a symlinked slug owned by `U` checks only the link (`find` never follows it, so no rung acts beyond it); a foreign owner always needs an administrator.
- **Depends:** P6.2 · **Parallel:** P6.4, P7.1, P8.1

#### P6.4 — Site lock ✅ (implemented 2026-11-30)
- **Goal:** §6.13.
- **Result:** `remote::tmp_guard` (the staging guard's walk, shared: `tmp_guard_walk!` + `words`; staging's `GUARD` = walk + its tail: the shared check now runs before staging's own functions are defined, same behavior); `remote::lock` (`LockName` = `apvm-lock-` + 16 hex of SHA-256(**the probe's physical plugins dir**), `LockToken`, `HolderInfo`, `LockHolder`, constant `LOCK` script: `lock`/`remove`/`refresh`/`read` behind the guard, all relative to the checked dir); `ops::lock` (`LockSite::new(&probe, &site)`, `SiteLock::acquire(transport, site, holder, wait, on_wait)` → `keep()` (heartbeat, `REFRESH_EVERY` 2 min; `Executor::with_heartbeat`, lost → remaining items `site_locked`) → `release()` / `leave(command)`, `read`, `remove(token)`, `may_remain`, `local_holder`, `STALE_AFTER` 30 min, `DEFAULT_LOCK_WAIT` 60 s; `LockFailure`, `LockWarning`, `Removal`); `Code::SiteLocked`, `Error::Lock`; `SiteReport::warnings: Vec<SiteWarning>` (`SiteWarning::Lock`); `SessionOptions::with_lock_wait`; `Executor::execute` returns the in-flight command; `PlanWarning::SameInstall` (sites of one inventory server with the same physical plugins dir and lock path; a different lock path fails each of them at plan, `invalid_input`); `SiteCommands::recording` (lock calls reported as `site lock` commands); `SiteManager::{lock_holder, unlock}`. `apply_site`: probe → lock (busy: polls 1/2/4/5 s, each new holder a `SiteStep`; past the wait → items blocked `site_locked`) → executor → release, or `leave` after an in-flight command (nothing sent, `LeftInFlight`); a take whose call failed after sending → `MayRemain`. Stale break: move into a private `apvm-lock-brk.*` dir, remove only if the token read before still matches and it is still stale (mtime survives a rename: APFS, GNU coreutils 9.7, busybox), else put back (`mv -n -T`, kept only if the moved lock left; plain `mv -n` where `-T` is missing once the name is free: a lock made in between gets it as `<name>/l`, reported). A `mkdir` that fails on a lock released before the check is retried (3 tries).
  - **Deviations:** key = the walked plugins dir, not a realpath of `path` (the probe has none; it is the verified dir every mutation writes, and two spellings of one install share it); the holder is written inside the constant guarded script (data as positional parameters), so no redirect statement kind; an unsafe `remote_tmp_dir` at lock time is `staging_failed` (same guard, same rule); lock command failures are `site_locked`.
  - **For P7.4:** `SiteManager::lock_holder(site, reporter) -> Option<LockHolder>` → confirm → `SiteManager::unlock(site, &shown, reporter) -> Removal` (removes only the shown lock, by token; deviation from §8.1's one-call `unlock`, so the CLI can confirm first). **For P7.1/P7.2:** `--lock-wait` → `with_lock_wait` (still to wire); `SiteReport::warnings` and `PlanWarning::SameInstall` are rendered (merge with P7.1: `words::site_warning` kinds `stale_lock_removed`/`lock_left_in_flight`/`lock_may_remain`/`lock_release_failed`/`lock_vanished`/`lock_replaced`, `same_install`; text `warn:` lines after the results, JSON in each site's `warnings`). **For P9.1:** wrap `run_wp` the same way. **Known limits:** one call outlasting 28 min (a `command_timeout_secs` raised that far, retries included) can have the lock broken mid-call; the next `keep` stops the site. A break whose put-back was skipped, or a script killed mid-break, leaves an `apvm-lock-brk.*` dir (0700, holder file only; harmless clutter): not swept automatically (rare, and a sweep adds a second recursive removal to the script; the safe pattern would be move into a private dir, re-check owner and age > 30 min, remove), P7.4 may list them. Sites under two inventory server entries for one host are not grouped as one install (needs a host identity). **Fix audit (2026-11-30):** heartbeat; no break of a fresh holder-less lock; no put-back over a new lock; released-lock retry; same-install aliases with different lock paths refused. Recheck: refresh re-checks owner + token after its `touch`; a failed holder write removes only a lock proven its own (token, via the break's move-aside path), else `rmdir`, else left (`MayRemain`); keeps inside a step (between the two reads, before the command and the re-read); after the P6.3 merge each ownership check and repair keeps the lock before it is sent (`OwnEnd::LockLost` → `site_locked`, `failed` once a repair ran; a lost repair stays in flight).
- **Tests:** `remote::lock` (goldens, name/token/holder rules, output grammar, the real script through `sh`: take/busy/release by token, stale break, a lock retaken during a break put back (shim), a fresh holder-less lock never broken, no put-back over a new lock (GNU/busybox `-T`, BSD `<name>/l`), a released lock retaken, refresh (own token only), link/file at the name never taken or removed, unsafe/missing/read-only dir), `ops::lock` (paused clock: poll timing, refresh every 2 min and lost/failed refreshes, `site_locked`, stale warning, codes and `may_remain`, release outcomes, `leave` sends nothing, read/remove), `manager` (lock around steps, busy blocks everything, wait shown once, warnings + events, in-flight leaves the lock, a lost take, a long run refreshed / taken over, same-install warning, aliases with different lock paths refused), `apply` (a beat per step; a lost lock stops the rest `site_locked`), hermetic lab (real script: released, busy → `site_locked`, stale broken); E2E `lock_e2e.rs` (CI step added): another run's lock → `site_locked` / wait then run; stale broken, root's kept; a refreshed lock stays held past the stale age, a taken-over one is lost; lock left after an in-flight activation.
- **Depends:** P6.2 · **Parallel:** P6.3, P7.1, P8.1

### P7 — Lifecycle front ends

#### P7.1 — cli: shared plumbing ✅ (implemented 2026-11-30)
- **Result:** `commands/wp/args.rs` `RunArgs` (`--dry-run`, `-y/--yes`, `--json`, `-j`; `--lock-wait` comes with P6.4's lock, `--allow-file-mods` with the commands it applies to); `commands/wp/lifecycle.rs` (not wired to a command yet: `expect(dead_code)` outside tests until P7.2): `Job { request, options, targets, run, flags }`, `Engine` trait (`plan`/`bind`/`apply`; `ManagerEngine` = `SiteManager` over SSH, strict host keys, binds without packages), `execute` (terminal) / `run` (injected console): load + resolve targets (warnings; refusals exit 1, nothing started) → run log `<time>-<operation>.log` → plan → text plan → `Gate` → bind → apply → report. `lifecycle/confirm.rs`: `Reason` (switch, uninstall/reinstall, reset, delete, replace; `ownership --fix` needing root is P7.4's), `Confirmation { changes, sites, reasons }` (`Apply N changes on M sites (<reasons>)? [y/N]`), `Gate::of(confirmation, dry_run, yes)` = `DryRun | Apply | Ask`; no terminal → `confirmation_required` (exit 1, "pass -y … or --dry-run"); declined → `Aborted. Nothing changed.` (exit 0; with `--json` on stderr, and the aborted document on stdout). `lifecycle/text.rs`: plan (`Sites` with each site's WordPress user, `SITE PLUGIN NOW ACTIONS`, `note:`/`warn:` lines, failed sites + `diagnose:`), a text dry run ends `Dry run: nothing changed (applying asks: <reasons>).` (no parenthesis when nothing would ask); result (`<mark> SITE PLUGIN OUTCOME DETAIL`; done items' verified steps in words via the applied plan (`lifecycle/record.rs` `PlanRecord`: step actions, batch/site warnings, item notes); under a non-success: `done before it stopped`, `stopped at` (command, exit, stderr), `site shows`, `switched off, not turned back on`, item warnings), summary (`Nothing to do.` only without items and failed sites), `OPCACHE_NOTE` once after `Report::files_changed()` (text only), exits `not_done` / `not_plannable` (`Failure::NotDone`, exit 1: a dry run with a blocked item **or a site that failed its preflight**). `lifecycle/json.rs` — **schema 1, stable for P7.2–P7.5** (`null` = absent; `{kind, message}` = a note or warning with a stable kind from `words`; selection warnings have kind `targets`):
  - dry run: `{schema, operation, dry_run: true, ok, confirmation: [reason]|null, sites: [{site, wp_user: {id, login, source}|null, items: [{plugin, now: {status, version, variant, variant_known}, disposition, code, message, steps: [{action, plugin, network, text}], notes: [{kind, message}]}], warnings: [{kind, message}]}], failed: [{site, code, message}], warnings: [{kind, message}], log}`;
  - result: `{schema, operation, dry_run: false, ok, files_changed, sites: [{site, ok, files_changed, wp_user: {id, login, source}|null (the user that acted, from the apply-time probe), error: {code, message}|null, items: [{plugin, outcome, code, message, steps_done: [{step, action, plugin, command}], failure: {step, action, plugin, command, exit_code, stderr, observed}|null, switched_off, notes: [{kind, message}], warnings: [{kind, message}]}], warnings: [{kind, message}]}], warnings: [{kind, message}], log}` (`step` = plan index; `action`/`plugin` `null` only for a step the plan does not describe; site/batch `warnings` and item `notes` are the plan's);
  - declined: `{schema, operation, dry_run: false, aborted: true, ok: true}`;
  - with `--json` stdout holds only the document, a confirmation's plan and question go to stderr. `lifecycle/words.rs`: every step (to do / done / `--json` kind), disposition, note and warning, item warning (`item_warning`), the WordPress user (`site test`'s wording), all site text escaped. Lib (additive): `SiteReport::wp_user` (`Option<ResolvedWpUser>`, filled by `apply_site` from the apply-time probe), `ResolvedWpUser::new`, `ops::model::PlanUser` (`User`/`Off`/`Missing`, `of(&SiteProbe)`), `BatchPlan::wp_user(site)` (filled by `SiteManager::plan`), public `ItemReport::new`, `SiteReport::new`, `Report::new`, `StepDone::new`, `StepFailure::new`, `SiteError::new`, `SiteFailure::new` (front ends' mappings and tests). CLI: `Failure::NotDone`, `list::code_diagnosis`, `remote::render::resolved_wp_user_text` shared.
- **For P7.2–P7.4:** build a `Job` (pass the command's `FlagMap`) and call `lifecycle::execute`; `PlanWarning::NoLoadSkipsOthers` and the §6.9 notes already render. P6.4's `SiteReport` warnings (lock, in flight) go where `result_text` says; P6.3's `ItemReport::ownership` where `item_details` says (P7.4); a new reason for `ownership --fix` needing root in `confirm::Reason::of`.
- **Tests:** 39 CLI unit (`wp::lifecycle`: flow over a fake engine — dry run never asks or applies and ends with its footer, blocked dry run exit 1, no terminal refused before bind, declined exit 0 (+ aborted document with `--json`), confirmed/`-y` apply, no confirmation needed, OPcache note once and never in `--json`, item not done exit 1, `--json` stdout one document + question on stderr, JSON plan/result shapes (notes, site/batch warnings, step `action`/`plugin`, acting user), unknown targets refused before the engine/log, the real engine refuses unknown sites without connecting; `confirm`: the gate matrix, reasons per verb and switch, counts; `text`: plan and result snapshots, summary, dry-run footer, escaping, fallbacks, exits; `words`: every step/disposition/note/warning/item warning/user; `record`) + `args` `RunArgs`; lib: `PlanUser::of` (picked/missing/off), `BatchPlan::wp_user` from `SiteManager::plan`, `SiteReport::wp_user` from `apply` (acted / failed probe / not probed), report constructors.
- **Depends:** P6.2, P5.2 · **Parallel:** P6.3, P6.4, P8.1

#### P7.2 — cli: `apvm wp activate | deactivate` ✅ (implemented 2026-11-30)
- **Result:** `commands/wp/{activate,deactivate}.rs` (`ActivateArgs`: TARGETS, PLUGINS, `--network`, `--keep-siblings`, `--no-health-check`, RUN; `DeactivateArgs`: `--no-load`; each builds a `Job` → `lifecycle::execute_or_refuse` (a refused slug: exit 1, JSON with `--json`), `lifecycle::PLUGIN_FLAGS`); `RunArgs::lock_wait` (`--lock-wait <SECS>`, default 60 = `DEFAULT_LOCK_WAIT`, 0–86400: a bound so a typo never waits forever) → `ManagerEngine::new(…, lock_wait)` → `SessionOptions::with_lock_wait`; P7.1's `expect(dead_code)` removed. Text: after a `health_check_failed` item, `recover: apvm wp deactivate <slug> -s <site> --no-load (the plugin is not loaded, so its deactivation hook does not run)` (§6.14; text only, `--json` has the code); `SiblingStaysActive` note names the edition that runs (`… only one edition runs per request, backwpup-pro (WordPress loads it first)`: `active_plugins` is sorted by file, two family folders sort as `<slug>/`; `words::note` takes the item's slug). Lib (additive): `SiteManager::plan` runs the pure planner with no sites first, so a request no site can satisfy (unknown project, no slug) is refused before any site is contacted (it was probed first).
- **Tests:** unit (`activate`/`deactivate` args → request/run, clap refusals, refused slugs; `args` `--lock-wait`; `text` recovery line only for `health_check_failed`; `words` which sibling loads first; `manager` bad request not probed); hermetic CLI (`cli_remote.rs`, fake-ssh + fake-wp + the real lock script): a switch refused without `-y`, dry-run footer, applied with `-y` (lock released, run log), repeat no-op; boot failure → `recover:` → `--no-load` (`--skip-plugins=hello` sent), `--no-health-check` sends no boot check; a held lock with `--lock-wait 0` → `site_locked` at once; absent → skipped; refusals before connecting. E2E `cli_wp_e2e.rs` (CI step "CLI activate/deactivate E2E"; shared harness helpers `crates/cli/tests/common/harness.rs`): `basic` hook once + no-op + deactivation hook; `parent` before `child`; `fatal-activate` failed (exit 254, excerpt), inactive; `fatal-load` → `health_check_failed` + `recover:`, a plain deactivate fails, `--no-load` recovers (hook not run); `guarded`/`guarded-pro` **installed as `backwpup`/`backwpup-pro`** (the CLI's families come from apvm's builders only): switch refused without `-y`, then done with pro's install routine logged at the boot check (pro 1.1.0); both named without `--keep-siblings` → `variant_conflict`, with it both active and booting; pro next to an active free with `--keep-siblings` → the note names pro, and `APVM_FX_GUARDED_LOADED` is `pro` with plugins loaded.
- **For P7.3/P7.4:** same pattern (`Job` + `execute_or_refuse` + `PLUGIN_FLAGS`; `--allow-file-mods` goes on their args, not `RunArgs`); `lifecycle::run` refuses a request no site can satisfy (pure planner, no sites) before the run log or engine exists.
- **Depends:** P7.1, P6.4 · **Parallel:** P6.3, P7.5, P8.1

#### P7.3 — cli: `apvm wp uninstall | reset | delete`
- **Goal:** two-phase removal from the CLI.
- **Changes:** `commands/wp/{uninstall,reset,delete}.rs`; per-verb consequences in the confirmation; `SKILL.md`.
- **Tests:** E2E:
  - **regression for D9:** `guarded` + `guarded-pro`, one active, both uninstalled → both cleanups ran;
  - a verify-only check shows WP-CLI's own `uninstall --deactivate` leaves the data;
  - independent removal: uninstalling `guarded-pro` while `guarded` stays active succeeds and keeps the shared data (note shown); with `guarded` inactive, the shared data is removed (note shown); `guarded` keeps working in both cases;
  - `reset` keeps files, clears data (`--activate` restores); `delete` keeps data;
  - `reset --activate --keep-siblings` must be exposed (`OperationRequest::Reset::keep_siblings`, P6.1): without it, an inactive plugin's activation switches an active sibling off, and resetting both siblings with `--activate` is `variant_conflict`;
  - foreign-owned dir repaired, then removed; `--all --exclude`; `--project`.
- **Rev 15 note:** `wp plugin uninstall --skip-delete` deletes the plugin's translation files (`languages/plugins/<slug>-*.{po,mo,l10n.php,json}`) before its `--skip-delete` branch (verified, WP-CLI 2.12.0). So `reset` changes files (`CommandKind::changes_files`): it is blocked under `DISALLOW_FILE_MODS` like the other file changes, and its confirmation says the translations go.
- **Depends:** P7.2, P6.3 · **Parallel:** P7.4, P7.5, P8.1, P8.5

#### P7.4 — cli: `apvm wp ownership` + `apvm site unlock`
- **Goal:** check/repair existing installs on demand; clear a stuck lock.
- **Changes:** `commands/wp/ownership.rs`; `site unlock` in `commands/site.rs`; `wp status --ownership` (§5.3, §6.15: the ownership check on each installed row, P6.3's check; `Expectations` gains it); `SKILL.md`.
- **Tests:** hermetic report; E2E `--fix` on `ftpsite` (no root) and `single` (`mirror` reports with the administrator commands; `mirror-root` acts as `mirror`, said in the output); `--dry-run`; `site unlock` shows the holder, asks, removes; nothing to unlock → exit 0; `wp status --ownership`: owned met, foreign owner not met (exit 1), check not possible undetermined (exit 3), text + `--json`.
- **Depends:** P7.1, P6.3, P6.4 · **Parallel:** P7.3, P7.5

#### P7.5 — napi: lifecycle + ownership ops
- **Goal:** `activate`, `deactivate`, `uninstall`, `reset`, `deletePlugins`, `ownership` from Node.
- **Changes:** `sites.rs`, types, tests; `status`'s `ownership` option (the napi counterpart of `wp status --ownership`, P7.4).
- **Tests:** hermetic runs per op, `dryRun` plans, report codes; `status({ ownership: true })` met / not met / undetermined.
- **Note:** `reset` must expose `keepSiblings` (with `activate`), as the CLI's `--keep-siblings` (P6.1).
- **Depends:** P6.3, P6.4, P5.4 · **Parallel:** P7.1–P7.4, P8.x

### P8 — Install

#### P8.1 — lib: staging ✅ (implemented 2026-11-30)
- **Goal:** §6.6.
- **Result:** `ops::staging::{Staging, StagingSite, StagedPackage, Verification, StagingFailure, StagingWarning, inspect, UPLOAD_TIMEOUT}`; `remote::{StagingDir, StagedZip, ChecksumTool, ChecksumProgram}` (`StagedZip` moved from `wp`, still re-exported there). `UploadScript::tee` takes only a `&StagedZip`. Codes `insufficient_space`, `upload_corrupted`, `staging_failed`, `internal_error` (`Error::Staging`, `Error::Internal`).
- **For P8.2:** `StagingSite::new(&probe, &site)` → `Staging::create` (tmp dir check, then sweep + `mktemp`, one round trip) → `upload(&PluginPackage)` per package (`df`, `tee`, `wc -c` + checksum; returns `StagedPackage { zip, verification }` for `WpCommand::install`) → `remove(self)` on **every** path after `create`, early returns and `?` included (returns all warnings; a failed removal is a warning; a dropped `Staging` leaves the dir to the 24 h sweep): wrap the steps between `create` and `remove` in one helper (`async fn with_staging(…, |staging| …)` that always calls `remove`) rather than removing per branch. Inspect zips with `staging::inspect` (blocking pool). The checksum tool runs by its absolute path; one that fails is `staging_failed`; size-only + warning only when the probe found none. Upload timeout 900 s.
- **Depends:** P4.2

#### P8.2 — lib: install execution ✅ (implemented 2026-11-30)
- **Goal:** §6.7 inside `apply`.
- **Result:** `ops/install.rs` (crate): `sources_to_stage` (the plan's install sources, once each, step order), `Stage` + `with_staging(stage, |uploads| steps)` (the one scope helper: create → upload each (space, send, verify; lock kept before the create and before each of those calls) → steps → `Staging::remove`, or `Staging::leave` after an in-flight command), `Uploads`/`Unstaged`, `install_timeout` = max(site `command_timeout_secs`, 900 s) (P1.3's open question: the site's value can only lengthen it). Staging runs **before the site's first step**, so a reinstall's deactivation/uninstall never runs without its verified package; a package that could not be staged blocks only its items, before any step, with the staging code (`staging_failed`, `upload_corrupted`, `insufficient_space`, `site_locked`, a transport `ssh_*`, `process_failed` for an unreadable local zip; only a transport failure or a lost lock stops the remaining uploads: `stops_the_rest`). Items the apply's fresh probe gates (`DISALLOW_FILE_MODS` set since the plan, without the plan's `--allow-file-mods`, carried as `BatchPlan::options`: `file_mods_blocked`, `Executor::with_file_mods`) are blocked before staging and stage nothing. The planner blocks every install whose package's `Requires PHP` / `Requires at least` the site does not meet (`BlockReason::RequirementsUnmet(Vec<Requirement>)`, code `requirements_unmet`, at plan and again at bind; replaces the `RequiresPhp`/`RequiresWordPress` plan warnings): the auditor saw a reinstall delete the plugin and its data before WordPress refused the package. The `Install` step is an ordinary verified step (`wp plugin install <staged> [--force]`, `Session::run_with_timeout`, `SiteCommands::install`, label `wp plugin install <zip>[ --force]`; staging calls reported as `staging create|space|upload|verify|remove`, `Recorder::relabel`), verified by `expect_after` (main file + version; mismatch → `verification_failed`, `Expect`'s text now shows file and version like `Observed`; a clean `replace` whose site already had that file and version is done with `ItemWarning::ReplaceUnconfirmed`, `unconfirmed_replace`; `decide` takes the precondition read (`found`): a re-read that shows the expected state the site did not have before confirms the step (`confirms`), so a replace that changed the version is `done` even after a non-zero exit (warning) or a lost connection). `Executor::with_staging(Result<StagingSite, SiteError>)` (from `apply_site`; none or an error blocks installs); cleanup runs before the lock's release. New `StagingWarning::LeftInFlight`, `SiteWarning::Staging` (every staging finding, also as `SiteEvent::SiteWarning`). Removed: `Unavailable`, `BlockReason::Unavailable`, `BatchPlan::block_unavailable`, the executor's block. Policies, switch, `DISALLOW_FILE_MODS` and ownership come from the planner (P6.1) and P6.3 unchanged.
- **For P8.3/P8.4:** render `SiteWarning::Staging` (CLI `words::site_warning` falls back to kind `other` now: add kinds such as `staging_left_in_flight`, `staging_cleanup_failed`, `sweep_skipped`, `no_checksum_tool`); inspect zips with `staging::inspect`; CLI words: `requirements_unmet` (block reason text), `replace_unconfirmed` (item warning kind).
- **Tests:** unit `ops::install` (20: policy matrix incl. replace keeping active without activation and reinstall order, version mismatch, failed install, in-flight install leaves staging + warning, create/corrupt/space/lost-upload/unreadable-zip failures blocking only their items, failed cleanup warning, two packages one dir, switch vs `--keep-siblings`, `DISALLOW_FILE_MODS` ± `--allow-file-mods` at plan and set since the plan, the lock kept before every staging call and lost at each, a same-version replace's warning, no/unusable staging settings), `ops::apply` (file-mods gate for uninstall/reset/delete, `unconfirmed_replace`), `ops::plan` (requirements blocked under every policy, at bind), `manager` (4: staged and cleaned up under the lock; every failure path removes staging then releases the lock; in flight leaves both; `DISALLOW_FILE_MODS` set after planning), `session`, `events`, `verify`; `FakeSite` answers staging scripts, uploads and `plugin install`. E2E `tests/install_e2e.rs` (7, CI step "Install E2E"): ownership on `single`/`ftpsite` (`2775`/`664`), replace, reinstall/skip/fail, switch/keep, two members, `writes-content` file, `Requires PHP: 99.0` blocked (fresh: nothing installed; reinstall/replace: plugin and data kept).
- **Depends:** P8.1, P6.3, P6.4 · **Parallel:** P7.x

#### P8.3 — cli: `apvm wp install --zip`
- **Goal:** batch installs of any zips.
- **Changes:** `commands/wp/install.rs` (zip sources); `SKILL.md`.
- **Re-confirm after bind:** a confirmation shown before `bind` must be asked again if `bind` adds a new confirmation reason (e.g. `network_restore`).
- **Tests:** hermetic CLI; E2E: 3 zips (incl. `parent` + `child`) onto 2 sites with `--activate` (`parent` first); `--dry-run` sends no mutating command.
- **Depends:** P8.2, P7.1 · **Parallel:** P8.4, P8.5, P10.1

#### P8.4 — napi: `install` (zips)
- **Goal:** zip installs from Node.
- **Changes:** `sites.rs`, types, tests.
- **Tests:** hermetic installs (fresh, each `ifInstalled` policy, `activate`), `dryRun` plan, report codes, invalid zip → `InvalidArg`.
- **Depends:** P8.2, P5.4 · **Parallel:** P8.3, P8.5

#### P8.5 — core: `build_package`, `install_build`
- **Goal:** build → package → install as a reusable core API.
- **Changes:**
  - `crates/core/src/deploy.rs`, `lib.rs` re-exports;
  - ~~`Error::Sites(#[from] apvm_sites::Error)` + `crates/napi/src/error.rs` mapping~~: done in P1.4 (napi maps it to `GenericFailure`; refine per code here).
- **Audit notes (rev 10):** a builder with one variant records no variant in its builds (`variants_built = []`); map such builds through that sole variant, as `plugin_hints` does.
- **Tests:** variant selection rules (multi-variant needs `--variants`; same-slug pairs rejected); slug mismatch; `install_build` over a `SiteManager` with fake transport and an injected built package (the build path is covered by existing pipeline tests + P8.6's gated E2E); napi status mapping.
- **Depends:** P8.2, P1.4 · **Parallel:** P8.3, P8.4, P7.x

#### P8.6 — cli: `apvm wp install <PLUGIN> <GIT_REF>`
- **Goal:** install apvm builds, cached or built on demand.
- **Changes:**
  - extract `SourceArgs` from `BuildArgs` (behavior and existing tests unchanged);
  - pending plan → confirm → build (build spinner) → bind → apply; `--dry-run` never builds;
  - `SKILL.md`.
- **Re-confirm after bind:** a confirmation reason in the bound plan that the confirmed plan lacked (e.g. `network_restore` from a built network-only package, P10.1) asks again; without a TTY it refuses with `confirmation_required` unless `-y`.
- **Tests:** clap tests (sources, `--variants`, conflicts); `apvm build` tests untouched and green; gated `APVM_E2E_BUILD` release install. Re-confirm: a bind that adds `network_restore` asks again (TTY), refuses `confirmation_required` (no TTY), applies with `-y`.
- **Depends:** P8.3, P8.5 · **Parallel:** P8.7, P9.x

#### P8.7 — napi: `apvm.installBuild`
- **Goal:** build + install from Node.
- **Changes:** `apvm.rs`, types, tests, README.
- **Re-confirm after bind:** as P8.6: a confirmation reason added by `bind` (e.g. `network_restore`) refuses with `confirmation_required` unless the call allowed it (`-y` equivalent).
- **Tests:** option validation (`variants` rules → `InvalidArg`); `dryRun` returns the plan without building; gated `APVM_E2E_BUILD` install. A bind that adds `network_restore` → `confirmation_required` unless allowed.
- **Depends:** P8.4, P8.5 · **Parallel:** P8.6, P9.x

### P9 — WP-CLI passthrough

#### P9.1 — lib: classifier + `run_wp` ✅ (implemented 2026-11-30)
- **Done:** `wp::classify` (pure, `&[S: AsRef<str>]` → `ReadOnly | MayWrite | Refused(Refusal)`; arguments first via `allowlist::wp_cli_arg`, then the command path = WP-CLI's positionals, prefix-matched against `READ_ONLY`; `search-replace` read-only only when its last `dry-run` is the bare flag and no `--export`/`--log`); `wp::classify::sets_user`; `ops::run` (`WpRun` classified on `new`, `allow_writes`, `with_timeout` 1–86400 s, `label`; `RunReport`/`SiteRunReport`/`RunOutput`/`RunWarning`, `NOT_RUN` = 255); `SiteManager::run_wp(targets, WpRun, reporter)`. Tests: classifier tables, fake-site runs, hermetic lab (verbatim args, user, exit), E2E `run_e2e.rs` (CI step added).
- **Decisions:** refused also `db connect` (alias of `db cli`, verified on the harness), `sql …` read as `db …` and `blog …` as `site …` (WP-CLI's top-level aliases; its other back-compat rewrites lead to nothing refused and stay may-write), and every editor: `post edit`, `config edit`, `--edit[=…]` (`vi` without a terminal); options-only arguments (`--info`) are may-write, no arguments refused. A lost or timed-out call leaves the lock in flight, read-only included. Timeout capped at 1500 s (`MAX_RUN_TIMEOUT_SECS`): `with_timeout` refuses more, a longer site `command_timeout_secs` is clamped (`RunWarning::TimeoutClamped`). All targets are probed before anything runs, then P6.4's `check_installs` (`RunReport::batch_warnings` with `SameInstall`; different lock paths → `invalid_input`). A may-write request without `allow_writes` is `invalid_input` (no `ConfirmationRequired` code in the library).
- **For P9.2/P9.3:** confirm (CLI) or reject `ConfirmationRequired` (Node) on `WpRun::classification().needs_confirmation()` before `run_wp`; a refused `WpRun::new` is `invalid_input` (`args[<i>]` or `args`). Output per site: `result` (`RunOutput {exit_code, stdout, stdout_truncated, stderr, stderr_truncated, elapsed}` or `SiteError`), `wp_user` (the `--user=<ID>` apvm added), `warnings` (`no_wp_user` → `wp_user_missing`, `timeout_clamped`, lock warnings as in P6.4); `RunReport::batch_warnings` (render like the plan's `same_install`); `RunReport::exit_code()` gives §5.5's code; `--timeout` maps to `with_timeout` (1–1500).

#### P9.2 — cli: `apvm wp run` ✅ (implemented 2026-11-30)
- **Done:** `commands/wp/run.rs` (+ `run/output.rs`): WP-CLI's arguments after `--` (clap `last`, verbatim, flag-like values included), `--timeout` 1–1500 (clap, exit 2), `-y`, `--json`, `-j`, `--lock-wait`. May-write asks on stderr (`Run `wp …` on N sites: <ids> (may write)? [y/N]`, nothing printed when nobody can be asked; `eval`/`eval-file`: `runs arbitrary PHP as the site's owner …`, `wp::classify::runs_php`); no terminal without `-y` → `confirmation_required`. One site: raw stdout/stderr, warnings on stderr, progress only on a terminal, exit = WP-CLI's (`Failure::Passthrough`, silent) or 255 (`Failure::NotRun`: refused arguments, unknown site, inventory, SSH, probe, lock, no confirmation). Several: per-site blocks (`── site · exit N · as user`, `  | ` stdout, `  ! ` stderr, escaped, tabs kept; `not run` + `diagnose:`), `batch_warnings` (`same_install` in a run's words; the selection's `SameWordPress` dropped when the probes confirm it) and `timeout_clamped` as `warn:`, exit 0/1. `--json` `{schema, operation: "run", command, classification, ok, exit, sites: [{site, exit, ok, stdout, stderr, truncated, elapsed_ms, wp_user, error, warnings}], warnings, log}` for any number of sites. E2E `cli_wp_run_e2e.rs` (CI step added).
- **Decisions:** "one target" = one resolved site; before the inventory resolves, one `-s` id and no other selector. Refusals are checked after resolving (the exit code needs the count), still before connecting. No `--dry-run` (§5.3). A declined prompt exits 0 for one site too (§5.5). **Audit fixes (2026-12-01):** an argument over 131071 bytes or arguments over 1 MiB together are `invalid_input` (`allowlist::wp_cli_arg`, `WpCli::arg`, `Refusal::ArgumentTooLong`/`TooLong`): the remote `exec` failed with 126, read as WP-CLI's; `WpRun::label` single-quotes empty words and words with spaces or quotes.

#### P9.3 — napi: `runWp`, `classifyWp`
- **Goal:** passthrough from Node.
- **Changes:** `sites.rs`, types, tests.
- **Tests:** `classifyWp` table parity with the library (incl. `--exec`/`--require` refused); may-write without `allowWrites` → `ConfirmationRequired`; refused → `InvalidArg`; hermetic run with verbatim tricky arguments.
- **Depends:** P9.1, P5.4 · **Parallel:** P9.2

### P10 — Multisite

#### P10.1 — lib: facts and rules ✅ (implemented 2026-11-30)
- **Goal:** §6.11 in probe + planner.
- **Result:** snippets `PLUGIN_HEADERS` (`[{file_hex, network}]`, `network` = WordPress's `is_network_only_plugin()`) and `SUBSITE_ACTIVATIONS` (`{current, sites: [{id, url, active_hex}]}`: every `blogs` row, URL = the one WordPress routes (`domain`+`path`, `siteurl`'s scheme; never `home`, which may name another host), each site's `active_plugins` read with `$wpdb` from its own options table (`maybe_unserialize`, no `switch_to_blog`/object cache), non-string or empty entries left out as `is_plugin_active()` compares strictly; `Error: not a multisite`, exit 1, on a single site), `WpCommand::{plugin_headers, subsite_activations}` (reads), strict `parse::{plugin_headers, subsite_activations}` → `wp::{PluginHeaders, SubsiteActivations, Subsite}` (files as bytes; a URL breaking §7's rule kept as none). Planner: gate `ops::plan::MULTISITE_MUTATIONS = false` (crate-private `plan_gated` and `SiteManager::with_multisite_mutations` open it in tests); behind it: `SiteInput::{headers, subsites}`, `PendingReads::{headers, subsites}` (read by `SiteManager` after `Requires Plugins`), a site activation of a network-only plugin (package header; a build's at `bind`; else the read) becomes `--network` / `Verify::Active(Network)`; a restore of a site activation too, never silently: `PlanWarning::NetworkOnlyRestore` (CLI confirmation reason `network_restore`); before uninstall/reset/delete/reinstall, each other site that activated the plugin gets `Action::DeactivateSubsite { slug, subsite: SubsiteRef { id, url }, cause }` in pass 1 after the plugin's own (network) deactivation, `Verify::InactiveOnSubsite(id)`; a network-active plugin also in the current site's own list: the network step expects `Active(Site)` and a site deactivation follows; a reinstall adds `PlanNote::SubsiteActivationsNotRestored { sites }`; new `Undetermined::{NetworkOnlyUnknown, SubsiteUnreachable}`. Executor: `SUBSITE_ACTIVATIONS` read with the subsite's `--url` (`Session::run_at`) must report `current == id` (else `undetermined`: WordPress routes an unknown path to the main site; `routed`) and show it active (else `state_drifted`); lock kept after that read and after the command (`Halt::LockLost` → `site_locked`, nothing sent); command via `Session::run_on_subsite` (`--url=<subsite>`, `--user`), verified by the same read (`Observed::Subsite`, `decide`; misrouted re-read → unknown). CLI words/JSON: `deactivate_subsite` steps with `subsite: {id, url}`, notes/warnings `subsite_activations_not_restored`, `network_only_restore`. `--network` on a single site stays `invalid_input` (P6.1). Docs: `crates/sites/README.md`, skill `references/sites.md` (rev 10 note: subsites as separate sites with one `path` get the same-WordPress warning on purpose).
- **Tests:** unit: snippet goldens/keys; parsers on real `multi` fixtures (`plugin-headers-multisite.json`, `subsite-activations-{multisite,subsite}.json`, `subsite-activations-single.stderr.txt`) and refused shapes; `wp::multisite`; planner tables (`ops::plan::tests::multisite`, 20: closed gate asks for no read, network-only, bind, subsite steps per removal and status, guards, unreachable URL); executor over `FakeSite` (`ops::apply::tests::multisite`: order, drift, refusal, lost, unreadable network); manager (reads only behind the open gate, network-only read, failed read fails the site); session `--url` override. E2E `tests/multisite_e2e.rs` (8, CI step "Multisite E2E"): both snippets on `multi`, a `--url` deactivation on `sub1`, the read on `single` refused, a site administrator `wp_user_invalid` ("not a super admin"), mutations still `multisite_unsupported`, sub1's URL kept with a foreign `home` (and an unknown path loads site 1), a network deactivation leaving the main site's own activation `active`, a missing subsite options table failing the read (`wp_command_failed`, exit 1).
- **For P10.2:** remove `MULTISITE_MUTATIONS`, `plan_gated`'s flag, `with_multisite_mutations`, `BlockReason::MultisiteUnsupported`; the open-gate tests then run as they are. Known limits: multi-network installs (a plugin network-active on another network is not seen); one `SUBSITE_ACTIVATIONS` read (one query per site of the network) before and after each subsite step; output past 8 MiB (about 100,000 own activations network-wide) fails the read (`wp_command_failed`); option filters of must-use plugins are not applied (the database is read); a plain `deactivate` of a network-active plugin also in the current site's own list ends `failed` showing `active` (only removals read the network); a build's `NetworkOnlyRestore` appears at `bind`, after the confirmation (P8.x: confirm again).
- **Depends:** P6.1, P4.2 · **Parallel:** P7.x, P8.x, P9.x

#### P10.2 — Enable multisite mutations (lib + cli + napi tests)
- **Goal:** remove `multisite_unsupported`.
- **Changes:** plan guard removal; docs; `SKILL.md`; NAPI tests.
- **Re-confirm after bind:** a confirmation shown before `bind` must be asked again if `bind` adds a new confirmation reason (e.g. `network_restore`, which builds on a multisite can add, P10.1): the CLI and napi ask again as P8.6/P8.7 say; verify it once mutations are open.
- **Tests:** E2E on `multi`: `network-only` auto network-activates; a plugin active only on subsite 2 is deactivated there before uninstall, and its cleanup is verified. A reinstall from a network-only build of a site-active plugin asks again after bind (no TTY: `confirmation_required`, `-y` applies).
- **Depends:** P10.1, P7.3, P8.3, P7.5 · **Parallel:** P8.6, P8.7, P9.x

### P11 — Docs and release 3.4.0
- **Goal:** ship.
- **Changes:**
  - root `README.md`; `crates/{sites,cli,core,napi}/README.md`;
  - final `SKILL.md` + `references/sites.md` (sudoers recipes incl. FTP-owned sites, requirements, codes, the WordPress user, the OPcache limitation, D24);
  - version 3.4.0 in `Cargo.toml`/`Cargo.lock`/`package.json`/`package-lock.json`/`SKILL.md`;
  - tag `v3.4.0` after CI is green.
- **Depends:** P0–P10 · **Parallel:** —

### P12 — Remove the temporary CI trigger
- **Goal:** CI triggers go back to `develop` pushes and PRs to `develop` only.
- **When:** right after `feat/site-deployment` is merged into `develop`, as a one-file PR to `develop`. Until then, once a PR to `develop` is open, every push runs CI twice (`push` + `pull_request`); that is expected.
- **Changes:** `.github/workflows/ci.yml`: drop the `feat/site-deployment` entry and its comment from `on.push.branches` (back to `branches: [develop]`); mark P12 done here.
- **Tests:** none (workflow config only).
- **Done when:** `grep -n 'feat/site-deployment' .github/workflows/ci.yml` finds nothing, and the next CI run on `develop` passes.
- **Depends:** P11 (branch merged) · **Parallel:** —

### P13 — QA mirror: a Docker copy of the shared QA site
A local container that matches the shared QA site (§3.7) closely enough that apvm's E2E runs against it instead of the real site, reached over SSH like the harness. Three sub-phases: the image (P13.1) and the capture (P13.2) in parallel, then the checks and CI (P13.3).

- **Design:** a `qa` Compose profile of the existing harness, not a second harness: it reuses the harness key, `known_hosts`, `ssh_config`, `env`, run lock, `verify.sh` and CI wiring. A separate service, not a fourth site in `target`, because the OS layer differs (Ubuntu + nginx + PHP-FPM 8.5 + CLI 8.3 + local MySQL vs Debian + Apache/mod_php 8.4 + a MariaDB service). One container, like the QA host (`DB_HOST=localhost`, socket).
- **Public repo rule:** nothing names the QA host: no domain, hostname, IP, site path, alias, other site on it, or the GitHub owner of `backwpup-helper`. Local-only, untracked: `tests/e2e/sites/.state/qa.env` (`APVM_QA_SSH_ALIAS`, `APVM_QA_SITE_PATH`: the real QA host and path) and `.state/qa.plugins.local` (P13.1); `.state/` is already ignored.
- **Mirror site path:** one variable, `APVM_E2E_QA_SITE_PATH` (default `/var/www/html/qa-site`), read by `lib/common.sh` and fed to the compose build ARG `QA_SITE_PATH`, the container's runtime `ENV` and `.state/env`. Captured paths are relative to the site root, so the mirror's path never has to equal QA's.
- **Decision (admin-surface plugins):** QA's three other active plugins are an admin surface and are **never named in the repo** (no slug, no version, not in `plugins.lock`, `facts.txt` or this plan). Whoever wants them adds their lines, same format, to `.state/qa.plugins.local`. Accepted known difference.

#### P13.1 — QA mirror image, compose profile, `harness.sh up --qa` ✅ (implemented 2026-11-30)
- **Goal:** `harness.sh up --qa` builds and starts a healthy mirror reachable as `ssh -F .state/ssh_config apvm-qa`.
- **Result:** `tests/e2e/sites/qa/`: `Dockerfile` (`ubuntu:24.04@sha256:562111b8…29e6b`, re-checked; the PPA key from keyserver.ubuntu.com checked against Launchpad's fingerprint `B8DC7E53946656EFBCE4C1DD71DAEAAB4AD4CAB6`; the listed packages provide every module name of QA's list in both `php -m` and `php-fpm8.5 -m`), configs, `plugins.lock` (columns kind, slug, version, status, source, checksum; source `core`, an https zip, or `git:<ARG>:<tag>`; plugin zip SHA-256s and the helper's `tree-sha256` (a digest of the clone's files, `tree_digest`; a commit id would reveal the repository through GitHub's commit search) pinned 2026-11-30), `apvm-qa.sh` (`image|start|reset|health`; `image` downloads and checks every lock row, writes `/usr/local/share/apvm-qa/installed.lock` = what was installed, for P13.3's `if-absent:`), `entrypoint.sh`. `compose.yaml` service `qa`; `lib/common.sh` (`QA_*`, `qa_exec`, `service_running`, ports validated before arithmetic); `harness.sh` (`up --qa`, `down`, `ssh --qa`, `reset qa`, state rebuilt from running services); README section "QA mirror". Site path must be below `/var/www/html` in `[A-Za-z0-9._+-]` components (host and image check it).
- **Adjustments (verified):** the mirror's host keys go to `.state/known_hosts_qa` (env `APVM_E2E_QA_KNOWN_HOSTS`), not `known_hosts`: `ssh_e2e`'s `UpdateHostKeys` test asserts the target file's line count equals what ssh learns from the target, so mirror lines there fail it whenever both run (P13.3's `--known-hosts` uses the QA file). `sudoers` holds only `Defaults !log_allowed` and the `ubuntu` NOPASSWD rule: Ubuntu's stock `/etc/sudoers` already has `%sudo ALL=(ALL:ALL) ALL` and `Defaults env_reset, mail_badpass, secure_path, use_pty` (a copy would list them twice). `php-fpm8.5 --pid /run/php/php8.5-fpm.pid` (the package's conf leaves `pid` unset). Statuses not stated in §3.7 are inferred from "8 active" minus the 3 unnamed ones: `query-monitor`, `wordpress-beta-tester`, `transients-manager`, `backwpup-helper` active, `akismet`, `hello` inactive; `wp_beta_tester` = `{"channel":"development","stream-option":"rc"}`; P13.2's capture confirms or corrects both.
- **Audit fixes (verified against P13.2's `facts.txt`):** FPM `pm.max_children = 70` and `opcache.interned_strings_buffer=16` (CLI stays 8); `entrypoint.sh` stays PID 1's child with a TERM/INT trap (`mysqladmin shutdown`, no InnoDB crash recovery after a stop; `stop_grace_period: 30s`); ports `1-65535`, no leading 0 (octal in `$((…))`), the derived `+1000` ones too; `write_state` reads ports and site path back from the running containers; a failed `up` keeps the other service's state; CI's shellcheck now covers `qa/*.sh` (P13.3 adds `qa/tests/*.sh`).
- **Verified (macOS arm64, OrbStack):** build ≈ 70 s cold, image 1.19 GB; `up --qa` alone, then `up` (and the reverse) each rebuild env/known_hosts/ssh_config with both aliases logging in; `sudo -n -l` shows `(ALL : ALL) ALL` + `(ALL) NOPASSWD: ALL` with `use_pty`; `sudo -n -u www-data -g www-data`: umask `0002`, HOME `/var/www`; WP-CLI (PHP 8.3) reads 7.2-RC3; FPM 8.5 with the §3.7 ini, worker umask `0022`; nginx 1.24, MySQL 8.0, OpenSSH 9.6, sudo 1.9; modes of the fixed list as §3.7 (`db.php` a symlink); restart healthy in ≈ 5 s; `reset qa` restores a changed file, an added file, an option and `/tmp/apvm.*` in ≈ 1 s; with the mirror running, the default `verify.sh` (51 PASS, 0 FAIL, 2 INFO, 1 SKIP) and `ssh_e2e`/`probe_e2e`/`cli_remote_e2e` (21/15/6) pass; the helper with `APVM_E2E_BACKWPUP_HELPER_REPO` (cloned, `tree-sha256` checked, active) and without (left out); a `.state/qa.plugins.local` row installed and activated; `check-ignore` of `qa/.local/plugins.lock`. Not run here: Linux (P13.3's CI job covers it).
- **Depends:** P0 · **Parallel:** P13.2.

#### P13.2 — Capture script, self-check, baseline ✅ (implemented 2026-11-30)
- **Goal:** a read-only, sanitized capture of QA's facts, its self-check with fixtures, and the committed baseline.
- **Result:** `tests/e2e/sites/qa/`: `capture.sh` (POSIX `sh`, dash-safe), `facts.txt` (147 `contract.*` lines of QA's capture), `facts.ignore`, `tests/self-test.sh`, `README.md` (usage, self-check rules, the re-sync procedure). The rules (§3.7's commands as the files' owner, non-secret allowlist, literals compared by builtins only, address/email/token patterns, the `.version` rule, sudo headers as `<host>`) now live in `capture.sh` and its README. **Literal classes (audit):** whole tokens are matched in a line's *value* split on every byte outside `[A-Za-z0-9_-]` (`\001`/`\177`, which bash never splits on, mapped to spaces first); a token matches as the literal or a `-`-joined part (`V-*`, `*-V`, `*-V-*`: catches `"host"`, `root@host`, `host.sock`, `host-fpm.sock`; keys are fixed names and slugs, and a short `DB_USER` like `wp` is part of `wp-content`); a literal equal to a fixed value word (a hostname `ubuntu`) fails closed; a literal holding such a byte is a substring on the whole line (FQDNs, site dir, siteurl host, IPv4/IPv6), plus the siteurl host's registrable domain (last two labels: sibling vhosts); a multi-line secret is recorded line by line. Choices the spec left open:
  - arguments are `plugin:SLUG` / `theme:SLUG` (a bare slug cannot say which list holds it); none = the fixed set (`QA_PLUGINS`, `QA_THEMES`), printed by `capture.sh --slugs` for P13.3's lock comparison; a missing slug gives `contract.<kind>.<slug>.status=absent`;
  - `--self-test` reads a fixture on stdin (`@token|@substr|@const NAME VALUE` literals, `@sudo LINE` for the `sudo -n -l` parser, other lines as output); tests source the file with `APVM_QA_CAPTURE_LIB=1` for unit tests;
  - keys: `contract.mode..` for the site root, numbered `contract.sudo.{defaults,rule}.N` and `contract.sudo.header.{defaults,rules}`, `contract.ini.{web,cli}.<directive>` (18 directives from `-i`), `contract.pool.www.<key>` (8 keys of `www.conf`), `contract.const.<NAME>` (WP-CLI `--format=json`, or `undefined`), `contract.tool.<name>`, `info.os.arch` (the mirror may build aarch64), `contract.login.*`, `contract.owner.*`, `contract.<pkg>.present=no` for a missing package; `info.{site_fs,tmp_fs}.free_kb`;
  - whole tokens compare with `case $tok in "$v")` (builtin, immune to `test`'s operand parsing); a key that itself holds a literal is reported as `<withheld>`; the web FPM is fixed by `WEB_FPM=php-fpm8.5` / `WEB_POOL` (a move is a re-sync); `facts.ignore` globs match keys without `contract.`.
  - **Tests:** `self-test.sh` (223 assertions; ≈ 10–25 s on macOS): every plan fixture plus the audits' host shapes (31 positive, 17 negative, 1 refused) under each of `sh`, `dash`, `bash`, stderr naming the literal and key, never the value; 58 helper unit tests (incl. token parts, `split_safe`, `php_ini`, `php_ext`, `gather_constants` over a fake WP-CLI, `REQUIRED_CONSTANTS`, sudo parsing, a failing `grep` failing closed); baseline checks (only sorted `contract.*` lines that pass the self-check, a status for every fixed slug, `facts.ignore` line format and `if-absent:` slugs). shellcheck 0.11.0 (`-x`, with CI's globs plus `qa/*.sh qa/tests/*.sh`) and `dash -n` clean.
  - **QA run (2026-11-30, with every audit rule):** exit 0, empty stderr, 160 lines (147 `contract.*`, identical to `facts.txt`). Leak grep of the full output (incl. `info.*`) for every hostname/`-I` token, `DB_NAME`, `DB_USER`, site dir names, the domain, alias and admin slugs: none. No-write proof (README steps 3/5): `find` printed nothing (site, `/tmp`, `$HOME`), no other session in `who`/`ps`, `debug.log`'s owner, mode, size and mtime unchanged. Ubuntu's sudo may create `~/.sudo_as_admin_successful` on a first admin sudo (the one expected login-user write).
  - **Facts that differ from §3.7's text** (for P13.3's §3.7 update): `sudo` Defaults also hold `!log_allowed`; pool `pm = dynamic`, `pm.max_children = 70`; FPM 8.5 / CLI 8.3 (exact builds only in the local `info.*`); `php-fpm8.5 -m` lists `cgi-fcgi`, `lexbor` and `uri`; FPM `opcache.interned_strings_buffer` 16 (CLI 8); login groups also `audio cdrom dialout dip floppy lxd netdev plugdev video`.
- **Depends:** — · **Parallel:** P13.1, any phase.

#### P13.3 — `verify.sh --qa`, checks, CI job ✅ (implemented 2026-11-30)
- **Goal:** the mirror is checked against the baseline locally and in CI.
- **Result:** `verify.sh --qa` (only group `qa`; requires `APVM_E2E_QA` from `.state/env`, the default run `APVM_E2E_SITES`; `--qa` with a GROUP is refused; group and end resets plus the `INT`/`TERM` trap call `qa_exec apvm-qa reset`, `reset_qa` in `lib/verify.sh`); `lib/verify.sh` `run_framed HOST …` (`run_remote_with` now wraps it). `checks/qa.sh`: `qa.self-test` (P13.2's `self-test.sh`, `git -C "$E2E_DIR" check-ignore`, lock slugs = `capture.sh --slugs`), `qa.facts` (capture over SSH with `plugins.lock`'s slugs, copy in `<results>/qa-capture.txt`; `if-absent:` from `installed.lock`), `qa.info` (INFO), `qa.identity` (`APVM_BIN`, apvm's home/inventory/cache in the run's work dir, `--no-multiplex` so no master outlives the run; WordPress version from `plugins.lock`'s core row), `qa.wpcli-output` (INFO; FAIL when the last line is not a JSON array), `qa.reset` (`index.php` + `blogname`). CI job `e2e-qa-mirror` gates `CI`; `e2e-sites`' shellcheck covers `qa/tests/*.sh`. §3.7 updated from `facts.txt`.
- **Deviation:** `e2e-sites` does not also run `self-test.sh`: `qa.self-test` runs it in `e2e-qa-mirror` (one place; keeps `e2e-sites` unchanged).
- **Verified (macOS arm64, OrbStack):** `verify.sh --qa` 4 PASS, 2 INFO in ≈ 60 s (self-test ≈ 15 s), alone and with the target up; the mirror (no helper) differs from `facts.txt` only in the ignored keys; a `max_input_vars=1234` CLI ini drift fails `qa.facts` with the one-line diff; unset `APVM_BIN` fails `qa.identity` with the hint; SIGINT to the run's process group resets the mirror (a changed option restored), exits 130, leaves no lock; default `verify.sh` with the mirror up 58 PASS, 0 FAIL, 2 INFO, 1 SKIP, and with only the mirror up it stops with "the target is not up". shellcheck (CI globs) and actionlint clean. CI not yet run (estimate: image 4–6 min, cargo build 3–5 min, checks ≈ 1 min).
- **Depends:** P13.1, P13.2, P4.3 · **Parallel:** —

**Risks → mitigations (P13):** QA's identity in a public repo → the public repo rule, a `contract.*`-only baseline for the listed slugs, the self-check with secret values as literals, fixtures, review of each `facts.txt` diff; a write on QA during capture → WP-CLI only as the owner, no update checks, plugins never loaded, the Done-when proof; a red CI from routine updates → strict diff on `contract.*` only; drift makes the mirror lie → `qa.facts` + re-sync before releases; false confidence → the README's known differences, release testing on QA still happens; CI flakes from PPA, wordpress.org or GitHub → retries, downloads only at build, a separate job.

### Dependency overview

```
P0 (E2E target) ─────────────────────────────────────────────────────────────────────────
P1.1 ┬ P1.2 ┬ P2.1 ─ P2.2 ─ P2.3 ─────────────┐
     │      └ P1.6 ┐
     ├ P1.3 ───────┴ P2.4 ────────────────────┼──────────────┐
     ├ P1.4 ──────────────────────────────────┤              │
     ├ P1.5 ─────────────┐                    │              │
     └ P3.1 ┬ P3.2 ─ P3.3 ─ P3.4              │              │
            └ P4.1 ─ P4.2 ┬ P4.3              │              │
                          ├ P4.5(+P4.4) ─ P4.6(+P2.2, P4.3)
                          ├ P5.1 ─ P5.2 ◄─────┘ ─ P5.3 ─ P5.4 ◄─────┘
                          ├ P8.1
P1 ─ P4.4 ;  P4.4+P2.4 ─ P4.7
P4.1+P1.5 ─ P6.1 ─ P6.2(+P5.1, P4.5) ┬ P6.3 ┐
                               └ P6.4 ┴─ P7.5(+P5.4)
P6.2+P5.2 ─ P7.1 ─ P7.2(+P6.4) ─ P7.3(+P6.3) ;  P7.1+P6.3+P6.4 ─ P7.4
P8.1+P6.3+P6.4 ─ P8.2 ┬ P8.3(+P7.1) ─ P8.6(+P8.5)
                      ├ P8.4(+P5.4) ─ P8.7(+P8.5)
                      └ P8.5(+P1.4)
P6.4 ─ P9.1 ┬ P9.2(+P7.1) ;  P9.1+P5.4 ─ P9.3
P6.1+P4.2 ─ P10.1 ─ P10.2(+P7.3, P8.3, P7.5)
all ─ P11 ─ P12
P0 ─ P13.1 ┐
(QA) P13.2 ┴ P13.3(+P4.3)   (QA mirror; off the critical path)
```

**Critical path:** P1.1 → P3.1 → P3.2 → P3.3 → P4.2 → P5.1 → P6.2 → P6.3 → P8.2 → P8.3 → P10.2 → P11. NAPI phases never sit on it.

---

## 15. Enhancements (after 3.4.0)

| # | Enhancement | Notes |
|---|---|---|
| E1 | SSH passwords | `SSH_ASKPASS` + `SSH_ASKPASS_REQUIRE=force` (OpenSSH ≥ 8.4) with an env-fed helper, or an OS keychain; Windows spike first |
| E2 | `local` / `docker` transports in the inventory | Same scripts: local `sh -s`, `docker exec -i <c> sh -s` |
| E3 | Per-server staging reuse | One upload per server and identity |
| E4 | Manifests | Several apvm projects/refs in one plan |
| E5 | wordpress.org / URL sources | `wp plugin install <slug> --version=X` remotely |
| E6 | Deployment journal | `apvm wp history`: what went where, from which commit/sha256 |
| E7 | HTTP health check | Front-end request after activation |
| E8 | Rollback | Needs a backup of the previous plugin dir |
| E9 | Themes | Same engine |
| E10 | `config.json` hardening | `0600` + atomic write (it holds the GitHub token; today's save is a plain `fs::write`) |
| E11 | Core header parser reuse | `detect_wordpress_plugin_version` slices `&content[..8192]`, which panics if byte 8192 falls inside a multibyte character; delegate it to the P1.5 parser |
| E12 | `--slug` / `--with-dependencies` | Once stable WP-CLI bundles extension-command ≥ 2.3.0 |
| E13 | User-declared families | Inventory-level `PluginHints` for non-apvm free/pro pairs |
| E14 | `wp run --file` | Several WP-CLI commands under one lock and one confirmation |
| E15 | Version ranges in `status` | `--version '>=5.7'` (semver comparison) |

---

## 16. Decisions (finalized 2026-10-09)

| # | Decision | Final |
|---|---|---|
| 1 | Command noun | `apvm wp …` |
| 2 | Already-installed default | `--if-installed fail`; `--force` = replace |
| 3 | Variants (revised in rev 3) | Free and pro fully independent: nothing is blocked because of a sibling, both may be installed or active; activation next to an active sibling switches by default, `--keep-siblings` keeps both; pro-de/pro-en (same slug) conflict, `--force` replaces |
| 4 | Identity | `run_as = auto`: owner **and group** of the plugins dir; `login` kept as an option |
| 5 | Inventory file | `~/.apvm/inventory.json` |
| 6 | WordPress user (2026-11-23) | D23: `wp_user`, else the lowest-ID eligible admin (super admin on multisite), picked every run, never saved |
| 7 | OPcache (2026-11-23) | D24: documented + one note after file changes; no cache reset |
| 8 | QA mirror (2026-11-30) | P13: a `qa` profile of the harness mirrors the shared QA site (§3.7); facts re-captured read-only and sanitized; the public repo never names the QA host |
| 9 | Root ownership repair (2026-11-30) | apvm never runs `chown` as root, and a root identity never repairs (racy against the site's code, §3.5); `mirror-root` is accepted, deprecated, unlisted, warned about, and acts as `mirror`; a foreign owner is `ownership_unfixable` with reviewed administrator commands and their precaution (§6.8) |

---

## Sources

- WP-CLI handbook (Context7 `/wp-cli/handbook`); `wp-cli/extension-command` `Plugin_Command.php`, `CommandWithUpgrade.php`, releases; `wp-cli/wp-cli` `utils.php`, `Runner.php`, `Fetchers/{User,Base}.php` (v2.12.0), releases.
- WordPress `wp-admin/includes/class-wp-upgrader.php`, `file.php`, `plugin.php`; 7.1.3 `wp-includes/{capabilities,class-wp-user,class-wp-user-query,kses}.php`.
- ssh(1), ssh_config(5), sshd(8), sshd_config(5) (OpenBSD); sudo(8), sudoers(5) (sudo.ws); GNU coreutils `chown`.
- zip crate docs (Context7 `/websites/rs_zip_zip`).
- Local artifacts: `~/.apvm/cache/backwpup/commits/9.99.99/1dceea8/*` (pro-de/pro-en full-tree diff), `releases/5.7.6/*`.
