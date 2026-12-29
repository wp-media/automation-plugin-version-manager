# apvm sites — inventory, setup and `apvm wp`

apvm manages WordPress plugins on remote sites over SSH. It keeps them in a
**site inventory**: SSH **servers**, the WordPress **sites** on them,
**groups** of sites, and default SSH settings every server inherits
(`apvm server …`, `apvm site …`, `apvm group …`). `apvm wp …` lists,
checks, installs (zips and apvm builds), activates, deactivates,
uninstalls, resets and deletes plugins there, checks and repairs their
files' ownership, and runs any WP-CLI command.

Only these connect to your servers: the
[connection tests](#connection-tests--server-test-site-test-and-add)
(`server test`, `site test`, and the test `server add` / `site add` run
before saving), [`apvm site unlock`](#site-unlock) and every `apvm wp`
command: [`list`](#apvm-wp-list--plugins-on-sites) and
[`status | is-installed | is-active`](#apvm-wp-status--is-installed--is-active--assertions)
(read-only), [`activate | deactivate`](#apvm-wp-activate--deactivate--change-plugins),
[`uninstall | reset | delete`](#apvm-wp-uninstall--reset--delete--remove-plugins),
[`install`](#apvm-wp-install--install-plugin-zips-and-apvm-builds),
[`ownership`](#apvm-wp-ownership--owner-group-and-group-bits) and
[`run`](#apvm-wp-run--any-wp-cli-command). Every other inventory command
reads or edits the file only; removing a site, server or group changes
nothing on the server. Like every apvm command on a terminal, they may
check GitHub for a newer apvm in the background (`APVM_NO_UPDATE_CHECK=1`
turns that off).

Also here: [setup](#setup--requirements-sudo-wordpress-user) (requirements,
sudoers, the WordPress user, multisite, OPcache), [run logs](#run-logs),
[all exit codes](#all-exit-codes) and [all error codes](#all-error-codes).

Every command also takes `--json`, which the synopses do not repeat. Rules,
`notices`, the documents of a failure and of the inventory's changes:
[json.md](json.md). The other documents are here, in the sections "JSON of …".

## Setup — requirements, sudo, WordPress user

### Requirements

| Where | Needs |
|-------|-------|
| Your machine | The OpenSSH client (`ssh`; another program: `apvm server defaults --ssh-binary`); ≥ 7.6 for `--trust-new-host-key`. Key or agent login only: apvm runs ssh with `BatchMode`, so it never asks for a password or passphrase. Your `~/.ssh/config` applies (aliases, `ProxyJump`). Windows works, without shared connections (no multiplexing) |
| Server | SSH login with a key; POSIX `sh` (any login shell: apvm sends its scripts on stdin to `sh -s`); coreutils/findutils (`id`, `stat`, `ls`, `readlink`, `mktemp`, `tee`, `df`, `find`, `sed`, `chgrp`, `chmod`, …); a checksum tool (`sha256sum`, `shasum` or `openssl`; without one uploads are checked by size, with a warning); password-less `sudo` when the plugin files' owner is not the login user (or `runuser` when you log in as root). Ownership checks need a `find` with `-uid`/`-gid` (GNU findutils; busybox's has none) |
| Site | WP-CLI the identity can run (`--wp-cli` when it is not `wp` on the `PATH`; apvm is tested with WP-CLI 2.12); an installed WordPress at `--path`; `--url` on a multisite |

Not supported: SSH passwords, interactive `sudo` passwords, FTP/SFTP-only
hosts, Windows servers, hosts without POSIX `sh`. Run `apvm site test
<ID>` after setup: it checks all of the above, read-only, and prints the
fix for anything missing.

### Who WP-CLI runs as (the identity)

apvm runs WP-CLI as the **owner and group of the site's plugins
directory** (`--run-as auto`, the default), so new files get the owner,
group and group access the site already uses, and never as root unless
the site sets `--allow-root`:

| Plugins directory owned by | Runs as |
|----------------------------|---------|
| the login user, its primary group | the login user, no sudo |
| the login user, another group `G` | `sudo -n -u <login> -g G` when sudoers allows it, else the login user (no sudo at all on a setgid directory whose group it is in); new files are then checked, and a wrong group repaired with `chgrp` |
| another user `U`, group `G` | `sudo -n -u U -g G`, else `sudo -n -u U` with new files checked after; a root login uses `runuser -u U -g G` instead whenever runuser is installed and `G` has a name (sudo is then the fallback) |
| root | refused (`owner_is_root`) unless `--allow-root` |

A group `G` that is gid 0 is never passed as `-g` without `--allow-root`:
the identity keeps its own primary group (`sudo -n -u U`, or the login
user alone), new files checked after. A root login then skips `runuser`
(it needs `-g`) for that sudo; without sudo it is refused
(`owner_is_root` when runuser is installed, else `sudo_missing`).

`--run-as login` (the SSH user, no sudo) or `--run-as <USER>`, and `--owner
<USER>[:<GROUP>]`, override it. Unless a site's identity is root
(`--allow-root`), apvm's only root command is an optional read-only `stat`
(below); it never runs `chown` or any other change as root, and ownership
repairs run as the identity ([`apvm wp
ownership`](#apvm-wp-ownership--owner-group-and-group-bits)).

### sudoers recipes

The login user (`deploy` below) needs a password-less rule for the
identity. It must be `NOPASSWD: ALL` for that identity: apvm runs many
fixed-argv commands there (WP-CLI through `env`, `sh -c` scripts fixed in
apvm that take data only as arguments, `stat`, `find`, `wc`, `sha256sum`,
`tee`, `chgrp`, `rm`, …), never a shell that parses data. Edit with
`visudo` (or a file in `/etc/sudoers.d/`):

```text
# Sites whose files are www-data:www-data
deploy ALL=(www-data : www-data) NOPASSWD: ALL

# FTP-owned sites (files ftpuser:www-data, directories 2775): WP-CLI runs as
# ftpuser with group www-data, so new files stay ftpuser:www-data. Their group
# bits come from the umask and WordPress's FS_CHMOD_*; the site's default
# ownership policy (mirror) adds any the plugins directory grants.
# The plain form (ftpuser) is enough when ftpuser is a member of www-data.
deploy ALL=(ftpuser : www-data) NOPASSWD: ALL

# Optional: lets the probe read a plugins directory the login user cannot
# enter (e.g. inside a 0750 home); use the path `command -v stat` prints there
deploy ALL=(root) NOPASSWD: /usr/bin/stat

# Only if sudoers sets requiretty
Defaults:deploy !requiretty
```

When the FTP user itself is the SSH login, no rule is needed (it runs as
itself); with umask `0002` and setgid directories its new files already
get the group. A refused probe names the fix: the rule to add
(`sudo_not_allowed`, `sudo_password_required`), the `Defaults:<login>
!requiretty` line (`sudo_requiretty`), or installing sudo with such a rule
(`sudo_missing`). sudo logs every refused probe (syslog/journald): expect
those entries while you set a server up.

### The WordPress user

Plugin changes (install, activate, deactivate, uninstall, reset, delete)
and `wp run` pass WP-CLI `--user=<ID>`, so plugin code that runs then sees
an administrator, as in the dashboard. Reads (`list`, `status`, probes,
the boot check) never set a user.

| Site setting | User |
|--------------|------|
| unset (default) | picked on **every run**, never saved: the lowest-ID user whose capabilities include `activate_plugins`, `install_plugins` and `delete_plugins` (single site), or the lowest-ID super admin (multisite). None eligible: `site test` warns `wp_user_missing` and plugin changes are blocked with that code; `wp run` runs without a user, with a warning |
| `--wp-user <LOGIN\|EMAIL\|ID>` | that user, checked by every probe (`wp_user_invalid` when unknown or not eligible) |
| `--no-wp-user` (`wp_user: false`) | none, on purpose |

The user is shown by `site test` (`WordPress user  admin (#1, picked)`),
in every plan before you confirm, and in `--json` (`"wp_user": {"id",
"login", "source": "picked"|"configured"} | null`). Flag rules:
[site flags](#flags-1).

### Multisite

Give each site its `--url` (`site test` warns when `siteurl` differs). A
network-only plugin (`Network: true`) is always network-activated;
`--network` network-activates (or widens a site activation) and is
`invalid_input` on a single site. Removals first deactivate the plugin on
every site of the network that activated it on its own, and stop
(`state_drifted`) if one activated it again before the removal. A switch
of BackWPup free/pro that reaches beyond the targeted site asks first
(`network_switch`). Subsites added as separate inventory sites (same
`--path`, own `--url`) share one plugins directory: `site test` warns
about it. Details: [activate](#apvm-wp-activate--deactivate--change-plugins),
[removals](#apvm-wp-uninstall--reset--delete--remove-plugins).

### OPcache

After a run that changed plugin files (install, replace, reinstall,
uninstall, reset, delete) the text report ends with:

```text
Note: if PHP-FPM on these servers runs OPcache without timestamp checks (opcache.validate_timestamps=0), reload PHP-FPM to serve the new plugin code.
```

WP-CLI runs in its own PHP process, so it cannot clear PHP-FPM's OPcache,
and apvm never resets it: that would need a web-reachable PHP file or a
root reload of PHP-FPM. With the PHP default (`validate_timestamps=1`) new
code is served after at most `opcache.revalidate_freq` seconds. Otherwise
reload PHP-FPM yourself. With `--json` the note is a `hint` in `notices`.

## The inventory file

| Topic | Behavior |
|-------|----------|
| Location | `~/.apvm/inventory.json`. **`APVM_INVENTORY=<path>`** replaces it for one invocation (tests, CI, a second set of servers); an empty value means the default; a relative path is relative to the current directory |
| Missing file | An empty inventory. Reads (`list`, `show`, `server defaults` without flags) never create it; the first change does. A change refused after taking the lock (invalid value, unknown id) writes no inventory, but leaves the directory it created (`0700`) and the empty lock file (`inventory.json.lock`, `0600`); contradicting flags (`--user u --unset user`) touch nothing |
| Permissions | The file and its lock file are `0600`; a missing directory is created `0700` |
| Safe edits | Every change is one locked read-modify-write (lock `inventory.json.lock`, written atomically), so concurrent apvm processes never lose each other's edits. A refused change writes nothing. A change that changes nothing (`--user` to the same value) writes nothing |
| Locked | Writers wait at most **10 s** for another process's lock, then fail: `cannot lock the inventory with <path>.lock: another process held it for 10 s` + `edits hold the lock for milliseconds, so that process is likely stuck: stop it, then retry` (nothing written). Reads take no lock |
| Invalid file | Every command fails (exit 1), listing each problem with its location (`servers[1].host: …`), and the file is **never rewritten**: fix it by hand. Unknown fields are errors |
| Newer version | A file written by a newer apvm that this one can fully read is **read-only**: `list`/`show` work with a `warn` line; every change fails with `… it is read-only: upgrade apvm to change it`. One it cannot fully read fails every command (`… cannot be read: …; upgrade apvm`) |
| Symlinks | The file and its lock file must be regular files: a symbolic link (even a dangling one), a directory or a special file is refused (`refusing <path>: it is a symbolic link, not a regular file`) |
| No secrets | Only key *paths* are stored, never passwords or key contents |

## `apvm server` — SSH hosts

| Command | Arguments | Notes |
|---------|-----------|-------|
| `apvm server defaults` | `[SSH flags] [--ssh-binary <PATH>] [--unset <FIELD>]…` | No change flags = show. `--key` is the **one main key** every server uses unless it sets its own |
| `apvm server add <ID>` | `--host <HOST> [SSH flags] [--name <TEXT>] [--notes <TEXT>] [--no-test \| --trust-new-host-key]` | `<HOST>` may be an `~/.ssh/config` alias; `--key` overrides the default key for this server. Tests SSH before saving unless `--no-test` |
| `apvm server edit <ID>` | `[--host <HOST>] [SSH flags] [--name] [--notes]` + `[--unset <FIELD>]…` | At least one change (else exit 2). The id cannot change. Never connects (`apvm server test` does) |
| `apvm server list` | | Inventory order |
| `apvm server show <ID>` | | The record plus the **effective** (merged) SSH settings and where each comes from |
| `apvm server remove <ID>` | `[--cascade] [-y\|--yes]` | Refused while sites use it, unless `--cascade` (its sites are removed too and leave their groups). Asks first unless `-y` |
| `apvm server test <ID>…` | `[--trust-new-host-key]` | Logs in to each server named (a repeat counts once; up to 4 at a time) and reports the login user, its groups and tools. Exit 1 if any failed |

SSH flags (the same for `defaults`, `add` and `edit`): `[--user <USER>]
[--port <N>] [--key <PATH>] [--connect-timeout <SECS>]
[--jump <[USER@]HOST[:PORT]>[,…]] [--known-hosts <PATH>] [--ssh-config <PATH>]
[--multiplex | --no-multiplex]`. A server's own value wins over the default.

### Flags

| Flag | Meaning | Rule (checked by apvm; exit 1 otherwise) |
|------|---------|------------------------------------------|
| `<ID>` | Server id | `^[a-z0-9][a-z0-9._-]{0,63}$`, unique |
| `--host` | Host name, IP address or ssh_config alias | `[A-Za-z0-9._:-]`, no leading `-`, ≤ 253 |
| `--user` | SSH login user | `[A-Za-z0-9._-]`, no leading `-`, ≤ 64, not all digits, not `.`/`..` |
| `--port` | SSH port | 1–65535 (a non-number or > 65535 is exit 2) |
| `--key` | Private key file on this machine | `[A-Za-z0-9._/\:+-]`, `~` only as a leading `~/` (or `~\`), no `.`/`..`/empty component, no leading `-` |
| `--known-hosts` | known_hosts file to use instead of yours | as `--key`; never `none`, `NUL` or `/dev/…` (they would let any host key pass) |
| `--ssh-config` | ssh_config file to use instead of yours | as `--key` |
| `--jump` | Jump hosts, as `ssh -J` takes them | ≤ 8 comma-separated `[user@]host[:port]` hops, ≤ 1024 bytes, not `none`; a bracketed IPv6 address only in the last hop |
| `--multiplex` / `--no-multiplex` | Reuse one SSH connection per server (OpenSSH multiplexing; Unix only) | mutually exclusive (exit 2) |
| `--name` / `--notes` | Display name / free-form notes | 1–128 / 1–1024 characters; no control or invisible formatting characters (zero-width, bidi, …). Any other Unicode is fine |
| `--connect-timeout` | Seconds to establish a connection | 1–3600 (built-in: 15; a non-number, a negative number or one above 4294967295 is exit 2) |
| `--ssh-binary` (defaults only) | The ssh program: a path or a command name on `PATH` | as `--key` (built-in: `ssh`) |

- `--unset <FIELD>` clears a setting; repeatable or comma-separated
  (`--unset user,port`). The field is the flag's name: `user`, `port`, `key`,
  `connect-timeout`, `jump`, `known-hosts`, `ssh-config`, `multiplex`, plus
  `name`, `notes` (`server edit`) or `ssh-binary` (`server defaults`). The
  host cannot be unset. Any other value is exit 2. Setting and unsetting the
  same field in one command is exit 1, naming the flag you typed (`--user
  and --unset user contradict each other: pass only one`; `--no-multiplex
  and --unset multiplex …`).
- Paths are stored as given; `~` is expanded when used. A relative `--key`,
  `--known-hosts`, `--ssh-config` or `--ssh-binary` is saved but warned about
  (`warn  --key 'keys/id' is a relative path, …`): it is resolved from
  whatever directory apvm later runs in. Relative means not under the home
  directory (`~/`; on Windows also `~\`) and without a root (`/…`; on Windows also `C:\…` or `\…`). An `--ssh-binary`
  without a path separator (`/`; on Windows also `\`) is a command name
  looked up on `PATH`, not a path. Only a value the command changes is warned
  about (re-running `edit --key keys/id` does not warn again).
- An empty value (`--name ""`) is an error, not "unset"; `edit` and
  `defaults` then name the remedy (`to clear it: --unset name`).

### Effective SSH settings

Field by field: the server's value → `server defaults` → the built-in value
(connect timeout 15 s, multiplex on, program `ssh`). A field nobody sets is
left to your `~/.ssh/config` (or ssh's own default) — shown as
`not set … left to ssh_config`.

### Output

```text
$ apvm server add eu-1 --host 203.0.113.10 --user ubuntu --name "EU VPS"
Added server 'eu-1'.
$ apvm server edit eu-1 --port 2222 --unset name
Updated server 'eu-1': port, name.
$ apvm server edit eu-1 --port 2222
Server 'eu-1' is unchanged.
$ apvm server defaults --user deploy --key /home/me/.ssh/id_ed25519
Updated the SSH defaults: user, key.
$ apvm server list
ID           DESTINATION               SITES  NAME
eu-1         ubuntu@203.0.113.10:2222  2
staging-box  deploy@staging            0
$ apvm server show eu-1
Server 'eu-1'
  host   203.0.113.10
  sites  shop, blog

Effective SSH settings
  SETTING          VALUE                     FROM
  user             ubuntu                    server
  port             2222                      server
  key              /home/me/.ssh/id_ed25519  defaults
  connect timeout  15 s                      built-in
  known hosts      not set                   left to ssh_config
  ssh config       not set                   left to ssh_config
  jump hosts       not set                   left to ssh_config
  multiplex        on                        built-in
  ssh program      ssh                       built-in
$ apvm server remove eu-1 --cascade
? Remove server 'eu-1' and its 2 sites: 'shop', 'blog' (they also leave 1 group: 'qa')? [y/N] y
Removed server 'eu-1' and its 2 sites: 'shop', 'blog'.
They were removed from 1 group: 'qa'.
```

`DESTINATION` is what ssh connects to: `[user@]host[:port]` with the effective
user and port (an IPv6 host is bracketed before a port). With no servers,
`list` prints `No servers yet. Add one with: apvm server add <ID> --host <HOST>`.
`server defaults` (no flags) lists every SSH default, unset ones as
`not set (left to ssh_config)` or `not set (built-in: …)`.

### Confirmation (`server remove`)

- Without `-y`/`--yes`, apvm asks once on stderr (`[y/N]`; only `y`/`yes`
  confirms). Declining prints `Aborted. Nothing changed.` (exit 0).
- **Stdin must be a terminal to ask.** In scripts, pipes and CI pass `-y`;
  otherwise it fails with exit 1 (`… stdin is not a terminal; pass -y (--yes)
  to remove it without asking`) — a piped `y` is not accepted. With `--json`
  every question also needs stderr, where it is asked, to be a terminal.
- End of input (Ctrl-D) declines, like an empty answer.
- If what the question showed changes while you are answering (another
  process changes the server record — its host or settings —, its sites, or
  the groups they are in), nothing is removed: `server 'eu-1' or its sites
  changed while you were confirming; nothing was removed: run the command
  again`.
- An unknown server, a server in use without `--cascade`, or a read-only
  inventory fails before asking.

### JSON of `server`

The documents of the reads ([the others](json.md#server-site-and-group)). Records
appear as the inventory stores them (unset fields omitted).

```text
apvm server list --json      → {"schema": 1, "servers": [{"id", "host", …, "sites": ["shop", …], "destination"}]}
apvm server show <ID> --json → {"schema": 1, "server": {…, "sites": […]},
                                "effective": {"user": {"value": "ubuntu", "source": "server"} | null, …}}
apvm server defaults --json  → {"schema": 1, "defaults": {"ssh": {…}},
                                "built_in": {"connect_timeout_secs": 15, "multiplex": true, "binary": "ssh"}}
                                (after a change: the new defaults, and "changed": [field…] instead of "built_in")
```

`effective` fields: `user`, `port`, `identity_file`, `known_hosts_file`,
`ssh_config_file`, `proxy_jump` (each `{value, source}` or `null` = left to
ssh_config), and `connect_timeout_secs`, `multiplex`, `binary` (always set).
`source` is `server`, `defaults` or `built-in`. `destination` is
`[user@]host[:port]` with the defaults applied, as in the text and in `server
test`; `built_in` is what applies to a default that is not set.

### Errors and exit codes

Exit `0` success (also a declined confirmation), `1` any refusal or error,
`2` invalid arguments (clap: missing `--host`, unknown `--unset` field, a
port above 65535, `edit` without a change, `--multiplex` with
`--no-multiplex`).

Refused input lists every problem, one per line, under the flag you typed;
values are quoted, and control or invisible characters escaped (`U+001B`):

```text
Error: invalid server 'eu-1':
  --port: must be between 1 and 65535
  --key: contains U+0020; only letters, digits, '.', '_', '/', '\', ':', '+' and '-' are allowed, …
```

| Code (`--json`) | When | Message / remedy |
|-----------------|------|------------------|
| `invalid_input` | Refused flag values, unknown or taken id, set + unset of one field, a server in use | an empty value in `edit`/`defaults` + `to clear it: --unset <field>`; `server 'x' does not exist` + `'apvm server list' shows the servers`; `server 'x' already exists` + `change it with 'apvm server edit', or choose another id`; `server 'x' is used by N site(s): …` + `pass --cascade to remove those sites with it` |
| `inventory_invalid` | The file does not parse or breaks a rule | `<path>: invalid inventory:` + one problem per line + `fix the file by hand …, or point APVM_INVENTORY at another inventory` |
| `inventory_unsupported` | Written by a newer apvm this one cannot read | Upgrade apvm |
| `inventory_read_only` | A change to a newer (readable) inventory | Upgrade apvm |
| `inventory_io` | The file, its lock or its directory cannot be read/written/created, or is a symlink, directory or special file | Fix the path or its permissions |
| `inventory_locked` | Another process held the lock for 10 s | `edits hold the lock for milliseconds, so that process is likely stuck: stop it, then retry` |
| `confirmation_required` | `server remove` without `-y` and without a terminal, or the answer could not be read on the terminal (`cannot ask for confirmation: …`) | Pass `-y` |
| `inventory_changed` | The server, its sites or their groups changed during the confirmation | Run the command again |

```sh
apvm server defaults --user deploy --key ~/.ssh/id_ed25519
apvm server add eu-1 --host 203.0.113.10 --user ubuntu --name "EU VPS"
apvm server add staging --host staging-alias          # an ~/.ssh/config alias
apvm server add behind --host 10.0.0.5 --jump bastion.example.com
apvm server edit eu-1 --port 2222 --unset name
apvm server list --json
apvm server show eu-1
apvm server remove staging -y
apvm server remove eu-1 --cascade -y                   # also removes its sites
APVM_INVENTORY=/tmp/test-inventory.json apvm server list
```

## `apvm site` — WordPress installs on servers

| Command | Arguments | Notes |
|---------|-----------|-------|
| `apvm site add <ID>` | `--server <ID> --path <WP_ROOT> [site flags] [--group <ID>]… [--no-test \| --trust-new-host-key]` | The server must exist. `--group` (repeatable or comma-separated) adds the site to **existing** groups, in the same change (create them with `apvm group add`). Probes the site before saving unless `--no-test` |
| `apvm site edit <ID>` | `[--server <ID>] [--path <WP_ROOT>] [site flags] [--group <ID>]… [--unset <FIELD>]…` | At least one change (else exit 2). The id cannot change. `--server` moves the site to another server. `--group` only joins groups: it never leaves one (`apvm group edit <GROUP> --remove <SITE>` does). Never connects (`apvm site test` checks the edited site) |
| `apvm site list` | `[--server <ID>]… [--group <ID>]…` | Inventory order. Filters (repeatable or comma-separated): a site is listed when it is on any listed server **and** in any listed group. An unknown server or group id is an error (exit 1), never an empty list |
| `apvm site show <ID>` | | The record, its groups, where ssh connects, and the **effective** settings with where each comes from |
| `apvm site remove <ID>` | `[-y\|--yes]` | Removes it from the inventory (and from its groups); nothing on the server changes. Asks first unless `-y` |
| `apvm site test` | `[<ID>…] [-s\|--site <ID>]… [-g\|--group <ID>]… [--server <ID>]… [--all-sites] [--trust-new-host-key] [-j\|--jobs <N>]` | Probes the selected sites, read-only. At least one target; ids and the flags (repeatable, comma-separated) form a union in inventory order. `-j` sites at once (1–32, default 4), at most 4 per server. Exit 1 if any failed |
| `apvm site unlock <ID>` | `[-y\|--yes]` | Shows the site lock's holder, asks, removes only that lock ([below](#site-unlock)) |

Site flags (the same for `add` and `edit`): `[--url <URL>] [--wp-cli "<CMD>"]
[--run-as auto|login|<USER>] [--owner auto|<USER>[:<GROUP>]]
[--ownership mirror|check|off] [--plugins-dir <PATH>]
[--allow-root] [--tmp-dir <PATH>] [--timeout <SECS>]
[--wp-user <LOGIN|EMAIL|ID> | --no-wp-user] [--name <TEXT>] [--notes <TEXT>]`.

### Flags

| Flag | Meaning (built-in when unset) | Rule (checked by apvm; exit 1 otherwise) |
|------|-------------------------------|------------------------------------------|
| `<ID>` | Site id | `^[a-z0-9][a-z0-9._-]{0,63}$`, unique among sites |
| `--server` | The server the site is on | an existing server id |
| `--path` | The WordPress root on the server | absolute and canonical (no empty, `.` or `..` component, no trailing `/`, not `/`); no backslash, control or invisible character; no whitespace but spaces, no component starting or ending with a space; ≤ 4096 bytes |
| `--url` | Site URL, passed to WP-CLI as `--url` (needed on multisite) | `http(s)://host[:port][/path]`: lowercase scheme; DNS name, IPv4 or `[IPv6]`; path `[A-Za-z0-9._~/-]` and `%`-escapes, no `.`/`..` segment; no user info (never echoed back), query or fragment; ≤ 2048 bytes |
| `--wp-cli "<CMD>"` | The WP-CLI command (`wp`) | One string, split at ASCII spaces, tabs and newlines into ≤ 4 tokens of `[A-Za-z0-9._/+-]` (quotes are not syntax: they are refused). Either one program (a command name or an absolute path), or a PHP interpreter (`php`, `php8.3`, `php-8.3`, `ea-php81`, or an absolute path to one) + optional `-n`/`-q` + the absolute WP-CLI script. Wrappers (`sudo wp`, `env -u X wp`, `wp eval-file`) are refused. A value starting with `-` needs `--wp-cli=…` |
| `--run-as` | Who WP-CLI runs as: `auto` (the plugins directory's owner and group), `login` (the SSH user, no sudo) or a user (`auto`) | a user: `[A-Za-z0-9._-]`, no leading `-`, ≤ 64, not all digits, not `.`/`..`; the keywords are lowercase, and a user named `auto` or `login` in any letter case (`Auto`, `LOGIN`) is refused; `root` (any case) needs `--allow-root` |
| `--owner` | Who must own the plugin files: `auto` (the plugins directory's owner), `USER` or `USER:GROUP` (`auto`) | user and group as `--run-as`, but only `auto` is a keyword here, in any letter case: `Auto` alone is refused as the keyword (`a user cannot be named 'Auto': …`), and `auto:<group>` or `AUTO:<group>` because the keyword takes no group; `login`/`Login` is an ordinary user here; `root` (any case) as user or group needs `--allow-root` |
| `--ownership` | How ownership is checked and repaired (`mirror`) | `mirror` (repair group and group bits as the site's identity, never as root; a foreign owner is reported with one gated root command for an administrator, to run only while no process of another account can write there: stop PHP-FPM or the web server, cron/WP-Cron, and FTP/SFTP sessions of the site's users), `check` (report only), `off`; the deprecated `mirror-root` is still accepted but unlisted, acts as `mirror` (apvm never runs `chown` as root: it is racy against the site's own code), and `site add/edit/show` print a warning; anything else is exit 2 |
| `--plugins-dir` | Pins a plugins directory for a site that sets `WP_PLUGIN_DIR` (`<path>/wp-content/plugins`) | as `--path` |
| `--allow-root` | Allows WP-CLI as root and root-owned files (no) | a switch; `--unset allow-root` turns it off again (refused while `--run-as`/`--owner` name root). The library's refusal names the file field (`'root' needs allow_root: true`); apvm adds the flag remedy |
| `--tmp-dir` | Remote temporary directory for uploads and the site lock (`/tmp`) | as `--path`, and only `[A-Za-z0-9._/+-]` |
| `--timeout` | Seconds a remote command may run (each operation's own default) | 1–86400 (a non-number, a negative number or one above 4294967295 is exit 2) |
| `--wp-user` | The WordPress user plugin changes act as (WP-CLI `--user=<ID>`; reads never set one) (picked on every run: the lowest-ID user that may act on plugins, a super admin on multisite; never saved) | a login, email or ID, stored as typed (`7` stays the string `"7"`; `false` is the login `false`): 1–100 characters, no leading `-` (exit 2 unless written `--wp-user=-x`, then refused), no leading or trailing whitespace, no control or invisible character. Whether WordPress has it is checked by each probe (`wp_user_invalid`) |
| `--no-wp-user` | No WordPress user, on purpose (stored as `wp_user: false`) | a switch; with `--wp-user` it is exit 2 |
| `--name` / `--notes` | Display name / free-form notes | 1–128 / 1–1024 characters; no control or invisible formatting characters |
| `--group` (`add`/`edit`) | Join these existing groups | an existing group id (`group '<id>' does not exist` otherwise; nothing written) |

- `--unset <FIELD>` clears a setting back to its built-in value; repeatable
  or comma-separated (`--unset url,timeout`). The field is the flag's name:
  `url`, `wp-cli`, `run-as`, `owner`, `ownership`, `plugins-dir`,
  `allow-root`, `tmp-dir`, `timeout`, `wp-user` (back to picked), `name`,
  `notes`. The server and the
  path cannot be unset (exit 2), nor can a group be left with `--unset`.
  Setting and unsetting one field is exit 1 (`--url and --unset url
  contradict each other: pass only one`; `--no-wp-user and --unset wp-user …`).
- An empty value (`--url ""`, `--wp-cli " "`) is an error, not "unset"; `edit`
  names the remedy (`to clear it: --unset url`).
- Refused `--wp-cli` tokens are named by position, from 0:
  `--wp-cli[0]: must be a PHP interpreter (php, php8.3, php-8.3, ea-php81) when
  more tokens follow`, `--wp-cli[1]: must be an absolute path (WP-CLI runs from '/')`.
- Nothing is a local path, so nothing warns about relative paths: a relative
  `--path`, `--plugins-dir` or `--tmp-dir` is refused.

### Output

```text
$ apvm site add shop --server eu-1 --path /var/www/shop --url https://shop.example.com --group qa
Added site 'shop'.
It joined 1 group: 'qa'.
$ apvm site edit shop --run-as login --unset url
Updated site 'shop': url, run-as.
$ apvm site edit shop --group qa
Site 'shop' is unchanged.
$ apvm site edit shop --group prod --notes "main store"
Updated site 'shop': notes, groups.
It joined 1 group: 'prod'.
$ apvm site list
ID    SERVER  PATH           URL                       WP USER  NAME
shop  eu-1    /var/www/shop  https://shop.example.com  picked   Shop
blog  eu-1    /var/www/blog                            none
$ apvm site show shop
Site 'shop'
  name    Shop
  server  eu-1 (ubuntu@203.0.113.10:2222)
  path    /var/www/shop
  url     https://shop.example.com
  groups  qa, prod

Effective settings
  SETTING      VALUE                             FROM
  wp-cli       /usr/bin/php8.3 /opt/wp-cli.phar  site
  run as       login                             site
  owner        auto                              built-in
  ownership    mirror                            built-in
  plugins dir  /var/www/shop/wp-content/plugins  built-in
  allow root   no                                built-in
  tmp dir      /tmp                              built-in
  timeout      not set                           each operation's default
  wp user      picked                            built-in
$ apvm site remove shop
? Remove site 'shop' from the inventory (it also leaves 2 groups: 'qa', 'prod')? [y/N] y
Removed site 'shop'.
It was removed from 2 groups: 'qa', 'prod'.
```

Changes report the changed fields in a fixed order (`server`, `path`, `url`,
`wp-cli`, `run-as`, `owner`, `ownership`, `plugins-dir`, `allow-root`,
`tmp-dir`, `timeout`, `wp-user`, `name`, `notes`, then `groups`; `--no-wp-user`
is reported as `wp-user`). `WP USER` (`list`) and `wp user` (`show`) print the
login, email or ID, `none` for `wp_user: false`, or `picked` when unset (FROM
`built-in`); `--json` keeps the exact value. `show` prints `name`,
`url` and `notes` only when set; `server` is followed by where ssh connects
(`[user@]host[:port]`, as in `server list`). With no sites, `list` prints
`No sites yet. Add one with: apvm site add <ID> --server <SERVER> --path <WP_ROOT>`;
when filters match nothing, `No site matches the filters.` (exit 0).

### Confirmation (`site remove`)

As `server remove`: asked once on stderr unless `-y`/`--yes` (only `y`/`yes`
confirms; declining prints `Aborted. Nothing changed.`, exit 0); without a
terminal on stdin it fails (exit 1, `not removing site '<id>': it needs a
confirmation, and stdin is not a terminal; pass -y (--yes) to remove it
without asking`). If the site record or its group memberships change while
you answer, nothing is removed: `site '<id>' or its groups changed while you
were confirming; nothing was removed: run the command again`. An unknown site
or a read-only inventory fails before asking.

### Site unlock

`apvm site unlock <ID> [-y|--yes]` removes a **stuck site lock** (plan
§6.13): the directory each `apvm wp` change holds in the site's temporary
directory (`--tmp-dir`, default `/tmp`) while it works; a lock nobody
refreshed for 30 minutes is broken by the next run anyway (not where moving a
directory changes its time, as on f2fs and FreeBSD's UFS: there unlock it, or
remove a damaged one by hand). It probes the site, reads the lock as the
identity, and shows it:

```
Site 'shop' is locked: held by 'qa@laptop' (uid 33, pid 42, 'activate') since 2026-11-30T10:00:00Z.
Remove this lock of site 'shop'? [y/N] y
Removed the lock of site 'shop'.
```

- No lock: `Site 'shop' has no lock: nothing to remove.` (exit 0, nothing
  asked).
- Asked unless `-y`; without a terminal (with `--json`, stderr must be one too)
  it fails (exit 1, `confirmation_required`, `… pass -y (--yes) to remove it
  without asking`); declined: `Aborted. Nothing changed.` (exit 0).
- **Only the lock shown is removed** (by its token, as the identity; a damaged
  one, without a valid token, by its inodes and size, and only once it is over a
  minute old, two on some servers: before, `… another run may be taking it; try
  again later`, exit 1, `site_locked`): a lock another run took while you
  answered is left alone (`the lock of site 'shop' changed since it was shown
  (now held by …); nothing removed: run the command again to see it`, exit 1,
  `site_locked`); so is another account's entry (sticky `/tmp`) or anything but
  a lock directory at its name, refused as soon as it is shown, before any
  question (`… is not the site identity's lock (…); nothing removed: its owner
  or an administrator must remove it`), and so is a lock whose holder's token
  cannot be read (`cannot remove the site lock '…': …, so it may be a live
  run's; …`). Gone meanwhile: `The lock of site 'shop' was already gone: nothing
  removed.` (exit 0).
- An unknown site fails before connecting (exit 1); probe and SSH
  failures exit 1 with their code.

**When to use it:** a change or `wp run` that waited in vain ends with
`site_locked`, whose message has the holder and since when, and under
`diagnose:` prints (`--json`: a `hint`):

```
unlock: only if that run was interrupted: check that its process (pid 42 of 'qa@laptop') has ended and that no WP-CLI command of it still runs on the server, then run: apvm site unlock shop; otherwise wait (the next run removes a lock not refreshed for 30 minutes)
```

apvm cannot tell an interrupted run from a working one, and without its lock
two runs change the site at once: do not unlock unchecked. The line names the
run that held the lock last, which may have taken it during the wait; without
its pid or name when the lock's file has none or a name apvm would not write.
No such line when the lock was gone when it was to be read, or is not the site
identity's.

### After Ctrl-C

apvm cleans nothing up when Ctrl-C (or a kill) ends it during an upload or a
change, and the server may still finish the command it was sent. These stay:

- **the site's lock:** check as above, then `apvm site unlock <ID>` and
  `apvm wp list -s <ID>`, and run the command again; or wait 30 minutes
  (not on [f2fs and FreeBSD's UFS](#site-unlock): unlock it there);
- **an install's staging folder** on the server, `<remote_tmp_dir>/apvm.*`:
  an install on that site a day or more later removes it;
- **`apvm-ssh-*` folders** in this machine's temporary directory (ssh's
  options, no secret), after any command that was connected: apvm never
  removes them; delete them once no apvm runs.

During a build no site is locked or staged; what a build leaves is
[here](#apvm-wp-install--install-plugin-zips-and-apvm-builds).

### JSON of `site`

The documents of the reads ([the others](json.md#server-site-and-group)); records
appear as the inventory stores them (unset fields omitted; `wp_cli` as its token list,
`run_as`/`owner`/`ownership` as written; `wp_user` as `false` (no WordPress
user) or the login, email or ID string).

```text
apvm site list --json      → {"schema": 1, "sites": [{"id", "server", "path", …, "groups": ["qa", …]}]}
apvm site show <ID> --json → {"schema": 1, "site": {…, "groups": […]},
                              "effective": {"id", "path", "url" | null,
                                            "server": {"id", "host", "ssh": {…as server show…}},
                                            "wp_cli": {"value": ["wp"], "source": "built-in"},
                                            "run_as", "owner", "ownership", "plugins_dir",
                                            "allow_root", "remote_tmp_dir": {value, source},
                                            "command_timeout_secs": 600 | null,
                                            "wp_user": false | "<login>" | null}}
```

`source` is `site` or `built-in` for the site's settings (`server`,
`defaults` or `built-in` for SSH).

### Errors

Exit codes as for `apvm server` (`0` success or declined, `1` refusal, `2`
invalid arguments: missing `--server`/`--path` on `add`, unknown `--unset`
field or `--ownership` value, `edit` without a change). The codes are those of
the server table above; site-specific messages:

| Message | Code | Line apvm prints after it (or, in *italics*, what to do when it prints none) |
|---------|------|--------------------------------------------------------------------------------|
| `site 'x' does not exist` | `invalid_input` | `'apvm site list' shows the sites` |
| `site 'x' already exists` | `invalid_input` | `change it with 'apvm site edit', or choose another id` |
| `invalid site 'x':` + `--server: unknown server 'y'` | `invalid_input` | *fix the id (`apvm server list`), or add the server first (`apvm server add`)* |
| `invalid site 'x':` + `--run-as: 'root' needs allow_root: true` (or `--owner: user/group 'root' …`) | `invalid_input` | `root needs --allow-root: pass it, or name another user in --run-as/--owner`; after `--unset allow-root`: `--run-as/--owner name root, which needs --allow-root: keep it (drop --unset allow-root), or name another user there first` |
| `group 'x' does not exist` (`--group`) | `invalid_input` | `'apvm group list' shows the groups` (create it with `apvm group add`) |
| `server 'x' does not exist` (`list --server`) | `invalid_input` | `'apvm server list' shows the servers` |
| `site 'x' or its groups changed while you were confirming; nothing was removed: run the command again` | `inventory_changed` | *none: the message already says to run the command again* |

```sh
apvm site add shop --server eu-1 --path /var/www/shop --url https://shop.example.com
apvm site add legacy --server eu-1 --path /srv/legacy --wp-cli "/usr/bin/php8.3 -n /opt/wp-cli.phar" --run-as login
apvm site add ftpsite --server eu-1 --path /home/ftpuser/public_html --owner ftpuser:www-data --ownership check
apvm site edit shop --plugins-dir /var/www/shop/app/plugins --timeout 600
apvm site edit shop --unset url,timeout
apvm site list --server eu-1 --group qa --json
apvm site show shop --json
apvm site remove legacy -y
```

## Connection tests — `server test`, `site test` and `add`

They use the system OpenSSH client with the inventory's settings (§ effective
SSH settings): `BatchMode` (never a prompt), the key you configured, your
`~/.ssh/config` (or `--ssh-config`), your `~/.ssh/known_hosts` (or
`--known-hosts`), jump hosts. Connections to one server are shared
(OpenSSH multiplexing, sockets in `~/.apvm/ssh-mux`; off through jump hosts,
with `--no-multiplex`, and on Windows). Nothing on the server changes.

| Test | What runs (as the login user unless noted) | Shown on success |
|------|---------------------------------------------|------------------|
| server (`server test`, `server add`) | `id`, `printenv SHELL`, `command -v` of `sudo`, `runuser`, `sha256sum`/`shasum`/`openssl`, `wp` | `✓ connected`, then `login`, `groups`, `shell`, `sudo`, `runuser`, `checksum`, `wp` (`not found` when missing) |
| site (`site test`, `site add`) | the server's checks; a walk to the plugins directory (`<path>/wp-content/plugins`, or `--plugins-dir`) reading its owner, group and mode (root's `stat` through `sudo -n` when the login user cannot read it); the identity (the directory's owner and group: `sudo -n -u U -g G`, `runuser`, or the login user; `--run-as`/`--owner` change it) running `wp … cli version` in apvm's exact command shape; as that identity, `wp eval` of WordPress's facts and `test -w`/`df` checks | `✓ ready`, then `login`, `groups`, `plugins dir` (path, `owner:group mode`), `runs as` (prefix and uid), `new files` (owner and group at creation, or checked after), `WP-CLI` (version, path), `WordPress` (version, PHP, single site or multisite), `WordPress user` (`admin (#1, picked)`, `ops (#7, wp_user)` for the site's `wp_user`, `#7 (…)` without a usable login, `none (wp_user: false)`, or `none` with the `wp_user_missing` warning), `site URL`, `writable` (plugins and upgrade directories), `free space`, `file mods` (only when `DISALLOW_FILE_MODS` is set), then `warn` lines (e.g. the identity cannot write the plugins directory, the siteurl differs from `--url`, no checksum tool, a fallback identity) |

**Host keys.** Checked strictly: ssh refuses a host it has no key for, and
apvm never accepts one silently. `--trust-new-host-key` (`StrictHostKeyChecking
accept-new`, this run only) records an unknown key in the known_hosts file:
check the fingerprint first. A key ssh recorded is shown before the result
(`host key  trusted the new key of <host> and recorded it in <file>`). A
**changed** key is refused even with the flag. Warnings: a new key ssh could
not save (trusted for this run only), and a host certificate ssh refused
before trusting the plain key as new (that bypassed your certificate
authority).

**Failures** show `✗ <code>: <message>`, then remedies, one per line:

| Code | Means | Remedy apvm prints |
|------|-------|--------------------|
| `ssh_host_key_unknown` | No key known for the server or a jump host | check the fingerprint, then rerun with `--trust-new-host-key`; a ProxyCommand in your ssh_config runs its own ssh, which the flag does not reach |
| `ssh_host_key_changed` | The key differs from the known one (or from the one known for its address), or is revoked | possibly an attack: once the new key is confirmed, `ssh-keygen -R '<name>' [-f <known_hosts>]` (the name ssh printed, or the address for an address mismatch), then rerun with `--trust-new-host-key`; a **revoked** key: investigate, never `ssh-keygen -R` |
| `ssh_failed` | ssh failed for another reason; the line says which | an invalid host certificate: fix it on the server, never `--trust-new-host-key`; a ProxyCommand's own refusal; `RevokedHostKeys`/`HostKeyAlgorithms` in your ssh_config; the server's login shell did not run apvm's script (forced command, nologin) |
| `ssh_auth_failed` | Login refused | check the user, the key and `authorized_keys` (`--user`, `--key`); a key file others can read: `chmod 600`; a key ssh cannot load: convert or replace it |
| `ssh_unreachable` | Connection refused, unknown name, no route, not an SSH server, a jump host that cannot reach it | check `--host`, `--port`, `--jump` and the network |
| `ssh_timeout` | The connection timed out | network, firewall, or `--connect-timeout` |
| `ssh_connection_lost` | The connection dropped during the test | run it again |
| `ssh_missing` | No usable OpenSSH client | install one, or `apvm server defaults --ssh-binary <PATH>` |
| `invalid_input` | A local SSH file is unusable (missing key, a group-writable ssh_config, a known_hosts path with `%`, a system ssh_config ssh would refuse to include, …) | the flag to fix, or `chmod go-w` |
| `sudo_password_required`, `sudo_not_allowed`, `sudo_requiretty`, `sudo_missing` | sudo cannot run WP-CLI as the identity without a password | the message names the fix: the rule to add (`deploy ALL=(www-data : www-data) NOPASSWD: ALL`), `Defaults:deploy !requiretty`, or installing sudo; edit with `visudo` |
| `owner_is_root` | root owns the plugins directory (or would run WP-CLI) | give it to the site's user, or `--allow-root` |
| `plugins_dir_mismatch` | WordPress uses another plugins directory, a link the site could plant, or an `--owner` that does not own it | check who owns it, then `--plugins-dir <PATH>` (or `--owner`) |
| `wp_cli_missing` | The WP-CLI command cannot run as the identity, or is not WP-CLI | `--wp-cli "<CMD>"` |
| `not_wordpress`, `wp_not_installed` | No WordPress at `--path`, or no tables | check `--path` (or `wp core install`) |
| `timeout` | A probe step ran past the site's `--timeout` (default 300 s), or a server's test past 60 s plus the connect timeout of the server and each jump host | `--timeout <SECS>` for a site; for a server, try again |
| `probe_failed` | A step printed something apvm cannot read with certainty | the message says which step |
| `wp_user_invalid` | The site's `wp_user` is not a WordPress user of the site, or cannot act on plugins (single site: its capabilities lack `activate_plugins`, `install_plugins` or `delete_plugins`; multisite: not a super admin) | the message names the user WordPress found; `name a WordPress administrator (a super admin on multisite): apvm site edit <ID> --wp-user <LOGIN\|EMAIL\|ID>` (on `add`: `pass --wp-user …`), `or let apvm pick one on every run: apvm site edit <ID> --unset wp-user` (on `add`: `leave --wp-user out`) |
| `wp_user_missing` | **A warning, not a failure** (the test passes, reads work): `wp_user` is unset and no user is eligible, so plugin changes will be blocked. A `warn` line, its remedies indented below it | `name a WordPress administrator (a super admin on multisite): apvm site edit <ID> --wp-user <LOGIN\|EMAIL\|ID>`, `or run plugin changes without a WordPress user: apvm site edit <ID> --no-wp-user` (always `site edit`: `add` saves a site with a warning) |

Remedies name `apvm server edit <ID> …` / `apvm site edit <ID> …` for a
record in the inventory, and the flags to pass for one `add` is adding.

**`add` and a failed test.** The record (and its `--group`s) is checked first,
so refused input or a read-only inventory fails without connecting. After the
report, a failed test asks `The test failed (<code>). Save <server|site>
'<id>' anyway? [y/N]` on a terminal: `y` saves it (with a `warn` line) and
exits 0. On `n`, or when stdin (with `--json`, or stderr) is not a terminal,
nothing is written and it exits 1: `<kind> '<id>' was not added: its test
failed (<code>)[, and stdin is not a terminal to ask whether to save it
anyway]` (or `stderr`) + `fix the problem and
add it again, or pass --no-test to save it without testing`. `--no-test`
saves without connecting (it conflicts with `--trust-new-host-key`).

**Exit codes.** `0` every test passed; `1` any test failed (stderr ends with
`Error: <kind> '<id>' failed its test (<code>)`, or `Error: N of M <kind>s
failed the test`), an unknown id, an invalid inventory; `2` invalid
arguments (no id or target, `-j 0`).

**Output.** One block per server or site (`Server '<id>' (<destination>)` /
`Site '<id>' on server '<server>' (<destination>)`), a blank line between
them, and `N of M sites ready; K failed.` (`servers connected` for servers)
when there are several. `site test` warns on stderr about selected groups or
servers without sites, and sites that are the same WordPress install.
On a multisite, subsites added as separate sites (same `--path`, each its
own `--url`) get that warning on purpose: they share one plugins directory,
so a plugin removed through one is gone for all.
Unknown targets are refused before any connection, naming what you typed
(`<ID>: unknown site 'x'`, `--site: …`, `--group: …`, `--server: …`).

**`--json`** (the same document when tests fail; `wp_user` is `null` both for
`wp_user: false` and, with the warning `wp_user_missing`, when none is eligible):

```text
apvm server test <ID>… --json →
  {"schema": 1, "ok": bool,
   "servers": [{"server", "destination", "ok",
                "host_keys": {"recorded": [host…], "not_saved": bool, "refused_certificate": str | null},
                "login": {"user": {"id", "name"}, "group": {"id", "name"}, "groups": [gid…],
                          "shell", "sudo", "runuser", "checksum", "wp_cli"} | null,
                "error": {"code", "message", "problems": [{"location", "message"}],
                          "remedies": [str…]} | null}]}
apvm site test … --json →
  {"schema": 1, "ok": bool, "warnings": [str…],
   "sites": [{"site", "server", "destination", "ok", "host_keys": {…},
              "probe": {"login": {…},
                        "plugins_dir": {"path", "owner", "group", "mode": "0755", "read_by_root"},
                        "identity": {"switch": "login"|"sudo"|"runuser", "runs_as", "uid",
                                     "creation": "at_creation"|"check_after", "owner", "group"},
                        "wp_cli": {"version", "path"},
                        "wordpress": {"version", "php_version", "multisite", "siteurl", "home",
                                      "disallow_file_mods"},
                        "capabilities": {"plugins_dir_writable",
                                         "upgrade_dir": "writable"|"not_writable"|"missing"|
                                                        "missing_not_creatable"|"unknown",
                                         "tmp_free_kib", "content_free_kib"},
                        "wp_user": {"id", "login": str | null,
                                    "source": "picked"|"configured"} | null,
                        "warnings": [{"code": str | null, "message"}],
                        "php_notices": [str…]} | null,
              "error": {…as server test…} | null}]}
```

```sh
apvm server test eu-1                          # SSH works? who am I there?
apvm server test eu-1 --trust-new-host-key     # first contact, fingerprint checked
apvm site test shop
apvm site test -g qa --server eu-1 -j 8
apvm site test --all-sites --json | jq '.sites[] | select(.ok | not) | .error'
apvm site add shop --server eu-1 --path /var/www/shop          # probes, then saves
apvm site add later --server eu-1 --path /var/www/later --no-test
```

## `apvm group` — named lists of sites

| Command | Arguments | Notes |
|---------|-----------|-------|
| `apvm group add <ID>` | `[<SITE>…] [--notes <TEXT>]` | The sites must exist; none is fine (an empty group). The group is added last |
| `apvm group edit <ID>` | `[--add <SITE>]… [--remove <SITE>]… [--notes <TEXT>] [--unset notes]` | At least one change (else exit 2). The id cannot change. `--remove` takes a site out of the group only: the site stays in the inventory |
| `apvm group list` | | Inventory order, with each group's site count and members |
| `apvm group show <ID>` | | Its sites, in the group's order, and its notes |
| `apvm group remove <ID>` | `[-y\|--yes]` | Removes the group only: its sites stay. Asks first unless `-y` |

| Flag | Meaning | Rule (checked by apvm; exit 1 otherwise) |
|------|---------|------------------------------------------|
| `<ID>` | Group id | `^[a-z0-9][a-z0-9._-]{0,63}$`, unique among groups |
| `<SITE>…` (`add`), `--add`, `--remove` (`edit`) | Site ids; repeatable and comma-separated (`add qa shop,blog api`, `--add a,b --add c`) | each an existing site (`site '<id>' does not exist` + `'apvm site list' shows the sites` for the first unknown one: the `add` sites in order, or the `--add` ones, then the `--remove` ones; nothing written), `--remove` included. The group's own refusals (taken or invalid id, invalid `--notes`, a read-only inventory) are reported first |
| `--notes` | Free-form notes | 1–1024 characters; no control or invisible formatting characters. `--unset notes` clears them; an empty `--notes ""` in `edit` adds `to clear it: --unset notes` |

- A site named twice counts once; adding a member or removing a non-member
  changes nothing. Members keep their order; added ones go last, in the
  order typed.
- One site in both `--add` and `--remove` is exit 1 (`--add 'blog' and
  --remove 'blog' contradict each other: pass only one`), and so are
  `--notes` with `--unset notes`.
- Removing a site (`apvm site remove`, or `apvm server remove --cascade`
  for its server's sites) takes it out of every group in the same change.
  The groups stay, even when that leaves them empty.

### Output

```text
$ apvm group add qa shop blog --notes "release candidates"
Added group 'qa'.
It lists 2 sites: 'shop', 'blog'.
$ apvm group add empty
Added group 'empty'.
$ apvm group edit qa --add api --remove blog
Updated group 'qa': sites.
Added 1 site to it: 'api'.
Removed 1 site from it: 'blog'.
$ apvm group edit qa --add shop --unset notes
Updated group 'qa': notes.
$ apvm group edit qa --add shop
Group 'qa' is unchanged.
$ apvm group list
ID     SITES  MEMBERS
qa     2      shop, api
empty  0
$ apvm group show qa
Group 'qa'
  sites  shop, api
$ apvm group remove qa
? Remove group 'qa' from the inventory (the sites it lists stay: 'shop', 'api')? [y/N] y
Removed group 'qa'.
The sites it listed stay in the inventory: 'shop', 'api'.
```

Changes report `sites` (when the members changed), then `notes`. `show`
prints `notes` only when set, and `sites  none` for an empty group. With no
groups, `list` prints `No groups yet. Add one with: apvm group add <ID> [<SITE>…]`.

### Confirmation (`group remove`)

As `server remove`: asked once on stderr unless `-y`/`--yes`; without a
terminal on stdin it fails (exit 1, `not removing group '<id>': it needs a
confirmation, and stdin is not a terminal; pass -y (--yes) to remove it
without asking`). If the group's sites or notes change while you answer,
nothing is removed: `group '<id>' changed while you were confirming; nothing
was removed: run the command again` (`inventory_changed`). An unknown group
or a read-only inventory fails before asking.

### JSON of `group`

```text
apvm group list --json      → {"schema": 1, "groups": [{"id": "qa", "sites": ["shop", "api"], "notes": "…"}, …]}
apvm group show <ID> --json → {"schema": 1, "group": {"id": "qa", "sites": ["shop", "api"]}}
```

Records appear as the inventory stores them (`notes` omitted when unset).

### Errors

Exit codes as for `apvm server` (`0` success or declined, `1` refusal, `2`
invalid arguments: `add` without an id, `edit` without a change, an `--unset`
field other than `notes`).

| Message | Code | Line apvm prints after it |
|---------|------|---------------------------|
| `group 'x' does not exist` | `invalid_input` | `'apvm group list' shows the groups` |
| `group 'x' already exists` | `invalid_input` | `change it with 'apvm group edit', or choose another id` |
| `site 'x' does not exist` | `invalid_input` | `'apvm site list' shows the sites` |
| `invalid group 'X':` + `<ID>: …` / `--notes: …` | `invalid_input` | `to clear it: --unset notes` after an empty `--notes` in `edit` |
| `group 'x' changed while you were confirming; nothing was removed: run the command again` | `inventory_changed` | — |

```sh
apvm group add qa shop blog --notes "release candidates"
apvm group add later                          # empty for now
apvm group edit qa --add api,ftpsite --remove blog
apvm group edit qa --unset notes
apvm group list --json
apvm group show qa
apvm group remove qa -y
apvm site list --group qa                     # the sites of a group, with their servers
```

## `apvm wp list` — plugins on sites

```
apvm wp list TARGETS [<SLUG>… | --project <NAME>] [--status <STATUS>] [-j <N>]
TARGETS: -s|--site <ID>  -g|--group <ID>  --server <ID>  --all-sites   (at least one)
```

Read-only (no lock, no confirmation). Each site, `-j` at a time (default 4,
1–32; at most 4 calls per server), over the connections the connection
tests use (strict host keys: record a new key with `apvm site test
--trust-new-host-key` first):

1. the site probe (identity, WP-CLI, WordPress; § connection tests);
2. `wp plugin list --format=json` as the identity, plugins and themes
   skipped; PHP notices around it are skipped with a warning; output that
   cannot be read with certainty fails the site (`wp_command_failed`),
   never shows as an empty list;
3. the variant markers of the shown plugins that have them: one script as
   the identity running, per variant, `grep -F -q -- '<needle>'
   '<plugins dir>/<slug>/<marker>'` inside a constant `sh -c` check that
   first refuses a marker path that is not a regular file (a FIFO or device
   never blocks the site) (BackWPup pro: `inc/Pro/License/License.php`,
   `https://backwpup.de/` → `pro-de`, `https://backwpup.com/` → `pro-en`).
   A check that cannot tell (the file missing, unreadable or not a regular
   file, a refused `sudo`) never counts as "not found": the variant is
   `pro-?` with a warning.

A site whose connection fails (`ssh_unreachable`, `ssh_timeout`,
`ssh_connection_lost`) is tried again after 1 s and 3 s; other failures
are final. Each run writes `~/.apvm/logs/sites/<UTC time>-list.log`
(`0600`, the newest 50 run logs kept, by start time, then same-second
number, then command; a later run of the same command in the same second
gets `<UTC time>-list-2.log`, `-3`, … up to `-100`, like every `wp` run
log): each site's steps,
the commands with their exit and output (at most 4 KiB each, escaped),
warnings and results. A log that cannot be written is a `warn` line; the
list goes on.

| Selection | Shown |
|-----------|-------|
| none | every plugin WP-CLI lists, in its order: regular, must-use, drop-ins |
| `<SLUG>…` | the rows WP-CLI's own lookup takes for each slug (`hello` → `hello.php`), several when ambiguous, or the must-use plugin / drop-in that may hide it; slugs follow the slug rule (refused as `<SLUG>: '<value>' …`) |
| `--project <NAME>` | every slug of an apvm project (`backwpup` → `backwpup`, `backwpup-pro`); unknown: `--project: unknown apvm project '<name>' (known: backwpup, imagify, wp-rocket)` |
| `--status` | exactly that status: `active`, `active-network`, `inactive`, `must-use`, `dropin` |

| Variant (NAME column, `--json` `variant`) | When |
|---------|------|
| `free` | `backwpup` (its only variant, no marker) |
| `pro-de` / `pro-en` | `backwpup-pro` in its folder, exactly one marker found |
| `pro-?` | neither or both markers found (both: also a warning); a check that could not tell (also a warning); a single-file `backwpup-pro.php`; a `backwpup-pro/` row apvm cannot single out (another headered file in the folder) |
| — / `null` | any plugin without apvm variants |

### Output

```
SITE    PLUGIN        STATUS    VERSION  NAME
shop    akismet       inactive  5.7.2    Akismet Anti-spam: Spam Protection
shop    backwpup-pro  active    5.7.7    BackWPup Pro (pro-en)
blog    —             —         —        no matching plugins
✗ ftp: ssh_unreachable: the server cannot be reached over SSH: ssh: connect to host … Connection refused
  diagnose: apvm site test ftp
2 of 3 sites listed; 1 failed. Log: /home/me/.apvm/logs/sites/2026-11-30T10-22-31Z-list.log
```

`diagnose:` names `apvm site test <site>` for failures it reproduces
(`ssh_*`, `sudo_*`, and the probe's codes: `owner_is_root`,
`plugins_dir_mismatch`, `wp_cli_missing`, `not_wordpress`,
`wp_not_installed`, `plugins_dir_not_writable`, `probe_failed`,
`wp_user_missing`, `wp_user_invalid`); for any other code (`timeout`,
`wp_command_failed`, …), and for a `probe_failed` of the variant markers
step (`site test` does not run it), it is `see the run log <path>` (no
line without a log).

Site text (names, titles, versions) is escaped (`\u{1b}`). Progress goes to
stderr: a live block on a terminal, otherwise `site: started`, `site:
probing`, `site: ssh_unreachable; trying again in 1 s (attempt 2 of 3)`,
`site: ✓ done` lines. Warnings on stderr: target warnings (a group without
sites, two sites on one WordPress), then `warn <site>: …` (`WP-CLI printed N
other line(s) around the plugin list (first: …)`, `N plugin(s) have a file
name that is not valid UTF-8 and are not shown`, `N plugin(s) with a file
name that is not valid UTF-8 may be '<slug>'`, `the markers of several
variants of '<slug>' match: pro-de, pro-en`, `cannot read the variant
markers of '<slug>' (exit <N>: <first stderr line>); its variant is
unknown`).

### JSON of `wp list`

```json
{
  "schema": 1,
  "ok": false,
  "sites": [
    {"site": "shop", "ok": true, "attempts": 1,
     "plugins": [{"name": "backwpup-pro", "status": "active", "version": "5.7.7",
                  "file": "backwpup-pro/backwpup.php", "title": "BackWPup Pro", "variant": "pro-en",
                  "variant_known": true}],
     "unnamed": 0, "warnings": []},
    {"site": "ftp", "ok": false, "attempts": 3,
     "error": {"code": "ssh_unreachable", "message": "the server cannot be reached over SSH: …"}}
  ],
  "warnings": [],
  "log": "/home/me/.apvm/logs/sites/2026-11-30T10-22-31Z-list.log"
}
```

Site text is unescaped here (JSON escapes it); `version`, `title` and
`variant` may be `null`; `variant_known` is `false` for an undetermined
variant (`pro-?`) and `null` when `variant` is; `unnamed` counts the plugins
with a file name that is not valid UTF-8: they are on the site, but not in
`plugins`, and apvm cannot manage them; `log` is `null` when no log could be
written.

### Errors and exit codes

| Exit | When |
|------|------|
| 0 | every site listed |
| 1 | any site could not be listed (`Error: site '<id>' could not be listed (<code>)`, or `N of M sites could not be listed`; the others are shown); unknown ids, groups or servers (`invalid targets:` + `--site: unknown site 'x'`); a refused slug or project; an unreadable inventory |
| 2 | no target, `<SLUG>` with `--project`, an unknown `--status`, `-j` outside 1–32 |

Codes per site are the connection tests' (`ssh_*`, `sudo_*`, `not_wordpress`,
`probe_failed`, …) plus `wp_command_failed` (an unreadable plugin list) and
`probe_failed` for marker checks whose output cannot be read.

```sh
apvm wp list -s shop
apvm wp list -g qa backwpup-pro backwpup
apvm wp list --all-sites --project backwpup --json
apvm wp list --server eu-1 --status inactive -j 8
```

## `apvm wp status | is-installed | is-active` — assertions

```
apvm wp status TARGETS PLUGINS [--expect <STATE>] [--version <VERSION>] [--variant <VARIANT>] [--ownership] [-j <N>]
apvm wp is-installed TARGETS <SLUG>… [--quiet]          # = status --expect installed
apvm wp is-active TARGETS <SLUG>… [--network] [--quiet]  # = status --expect active (active-network)
PLUGINS: <SLUG>… | --project <NAME> | --all [--exclude <SLUG>[,<SLUG>…]]   (exactly one)
```

Read-only, the same per-site read as `wp list` (probe → `wp plugin list` →
variant markers of the shown plugins; retries, `-j`, strict host keys,
progress and `diagnose:` lines as there; `is-*` use the default 4 jobs).
**One row per site × plugin, absent ones included.** A plugin a must-use
plugin or drop-in of the same file name may hide is resolved by a second
read (`REGULAR_PLUGINS`, step `reading regular plugins`); nothing
regular behind it means the must-use plugin / drop-in itself is the row.
Each run writes `~/.apvm/logs/sites/<UTC time>-<status|is-installed|is-active>.log`.

| PLUGINS | Rows per site |
|---------|---------------|
| `<SLUG>…` | each slug, in order (repeats ignored), `absent` when not installed |
| `--project <NAME>` | the project's installed slugs; **every slug `absent` when none is** (an expectation is never met by an empty selection); unknown project: exit 2 before connecting |
| `--all [--exclude …]` | every regular plugin apvm can name (never must-use/drop-ins). Plugins it cannot select (unknown status, a name apvm cannot use in WP-CLI, a file name that is not valid UTF-8) are `warn` lines for a plain query; **with an assertion each is an undetermined row** (PLUGIN `—`, CHECK `? '<file>' …; --all cannot check it`, exit 3) unless `--exclude` names its folder/file name. `--exclude` slugs not installed are `warn` lines |

| `--expect` | Met when the status is |
|------------|------------------------|
| `installed` | anything but absent (must-use, drop-in included) |
| `absent` | absent |
| `active` | `active` or `active-network` |
| `active-network` | `active-network` |
| `inactive` | `inactive` |

- `--version`: the exact `Version` header (`5.7.7` ≠ `5.7.7.0`); a plugin
  without one never matches. Non-empty, ≤ 64 bytes, no control character.
- `--variant`: a variant some apvm project declares (`free`, `pro-de`,
  `pro-en`; else `--variant: unknown variant '<v>' (known: …)`, exit 2).
  A plugin without variants is not met; `pro-?` is **undetermined**.
- `--ownership`: each installed regular plugin's
  [ownership check](#apvm-wp-ownership--owner-group-and-group-bits) (one
  more read; report only, never a repair, no lock). Entries found → not
  met (`ownership: 2 entries not owned by uid 33: …`, the first 20 per
  kind); a check that cannot tell → undetermined (`ownership not
  checked: …`: the site's policy is `off`, a failed listing, busybox
  `find`, a check that could not be read, a must-use plugin or drop-in).
  `o+w` entries never mismatch; they are a `warn:` line after the table.
- `--expect absent` with `--version`/`--variant`: `--expect: an absent
  plugin has no version or variant to expect`; with `--ownership`:
  `--expect: an absent plugin has no files whose ownership to check`
  (exit 2).
- Absent with only `--version`/`--variant`/`--ownership`: not met (`not
  installed`).
- **Per row:** not met if any expectation is definitively not met (all
  listed, `; `-joined), else undetermined (the site cannot tell which
  plugin the slug names or its status, or `pro-?`), else met. Without
  expectations a row that was read is met.
- A site that cannot be read is undetermined for each of its rows, never
  "not installed".

### Output

```
SITE     PLUGIN        STATE     VERSION  VARIANT  CHECK
shop     backwpup-pro  active    5.7.7    pro-en   ✓
blog     backwpup-pro  inactive  5.7.7    pro-en   ✗ expected active, found 'inactive'
ftpsite  backwpup-pro  ?         ?        ?        ? ssh_timeout
✗ ftpsite: ssh_timeout: …
  diagnose: apvm site test ftpsite
1 met, 1 not met, 1 undetermined. Log: /home/me/.apvm/logs/sites/2026-11-30T10-22-31Z-status.log
```

`STATE` is `absent`, WP-CLI's status, or `?`; `VERSION`/`VARIANT` `—` when
none. `CHECK` is `✓`, `✗ <mismatches>` (`expected version '5.7.7', found
'5.7.6'`, `expected variant 'pro-en', found 'pro-de'`, `expected variant
'pro-en', but it has no variants`, `not installed`), `? <why>` (`the
variant is unknown ('pro-?')`, `several plugins match the slug`, …) or `?
<code>` for a failed site (a `--project`/`--all` failed site is one row,
PLUGIN `—`). A plain query (no `--expect`/`--version`/`--variant`) omits
`CHECK` unless a row could not be told, and ends with `N sites read.` /
`N of M sites read; K failed.`. Site text is escaped. `--quiet` (`is-*`)
prints nothing at all, progress and warnings included; arguments refused
before the run still print their error. With `--ownership`, each
checked plugin's `o+w` entries (`warn:`) and administrator commands
(foreign owner) follow the table, then one precaution (`this`/`it` for
one command, `these`/`them` for more):

```
shop akismet: warn: 1 entries are writable by others (o+w): /var/www/shop/wp-content/plugins/akismet/readme.txt
shop hello: run as root: l=$(find '/var/www/shop/wp-content/plugins/hello' ! -type d -links +1 -print) && test -z "$l" && chown -R -P -h -- +33:+33 '/var/www/shop/wp-content/plugins/hello'
precaution: apvm never runs this as root; review it, then run it as root only while no process of another account can write there: stop PHP-FPM or the web server, cron/WP-Cron, and FTP/SFTP sessions of the site's users
```

### JSON of `wp status`

```json
{
  "schema": 1,
  "verdict": "not_met",
  "ok": false,
  "rows": [
    {"site": "shop", "plugin": "backwpup-pro", "status": "active", "version": "5.7.7",
     "variant": "pro-en", "variant_known": true, "file": "backwpup-pro/backwpup.php",
     "check": "met", "code": null, "message": null},
    {"site": "blog", "plugin": "backwpup-pro", "status": "inactive", "version": "5.7.7",
     "variant": "pro-en", "variant_known": true, "file": "backwpup-pro/backwpup.php",
     "check": "not_met", "code": "expectation_not_met", "message": "expected active, found 'inactive'"},
    {"site": "ftpsite", "plugin": "backwpup-pro", "status": null, "version": null, "variant": null,
     "variant_known": null, "file": null, "check": "undetermined", "code": "ssh_timeout",
     "message": "…"}
  ],
  "sites": [{"site": "shop", "ok": true, "attempts": 1, "warnings": []}, …,
            {"site": "ftpsite", "ok": false, "attempts": 3, "warnings": [],
             "error": {"code": "ssh_timeout", "message": "…"}}],
  "warnings": [],
  "log": "/home/me/.apvm/logs/sites/2026-11-30T10-22-31Z-status.log"
}
```

`status` is `"absent"` for an absent plugin and `null` when unknown;
`check` is `null` for a row of a plain query that was read; `code` is
`expectation_not_met`, `undetermined`, or the failed site's code; `plugin`
is `null` for a failed site of a `--project`/`--all` query and for a
plugin `--all` cannot select (its `file` shown when WP-CLI printed one).
With `--ownership`, a row whose check ran also has `ownership` (the
[ownership object](#json-of-wp-ownership)); why a check did not run is in `message`.

### Exit codes

| Exit | When |
|------|------|
| 0 | every row met (a plain query: every site and row read) |
| 1 | only: a row definitively not met (`Error: N of M checks not met`), whatever else |
| 2 | refused before connecting: invalid arguments (no target, no PLUGINS or two forms, `--exclude` without `--all` (names `--all`), unknown `--expect`, `--quiet` with `--json`), unknown site/group/server, unknown project or variant, a refused slug, `--expect absent` with `--version`/`--variant`/`--ownership`, an unreadable inventory |
| 3 | nothing not met, but a row or site could not be checked (`Error: N of M checks could not be made`): unreachable, probe failed, unknown variant, a slug the site cannot resolve, an ownership check that could not tell |

```sh
apvm wp status -g qa backwpup-pro --expect active --variant pro-en --version 5.7.7
apvm wp status -s shop akismet hello                 # plain: state, version, variant
apvm wp status --all-sites --project backwpup --expect installed --json
apvm wp status -s shop --all --exclude akismet --expect active
apvm wp is-active -s shop backwpup-pro --quiet && echo "pro is active"
apvm wp is-active -s multi akismet --network
apvm wp is-installed -g qa backwpup --json
apvm wp status -g qa backwpup-pro --ownership         # owner, group, group bits
```

## `apvm wp activate | deactivate` — change plugins

```
apvm wp activate TARGETS PLUGINS [--network] [--keep-siblings] [--no-health-check] RUN
apvm wp deactivate TARGETS PLUGINS [--no-load] RUN
PLUGINS: <SLUG>… | --project <NAME> | --all [--exclude <SLUG>[,<SLUG>…]]   (exactly one)
RUN:     [--dry-run] [-y|--yes] [-j|--jobs <N>] [--lock-wait <SECS>]
```

**Plan → confirm (when needed) → apply → verify → report.** Per site
(`-j` at once, default 4, at most 4 per server): probe + `wp plugin list`
→ a plan, shown first (`SITE  PLUGIN  NOW  ACTIONS`, `note:`/`warn:`
lines, failed sites with `diagnose:`); then, per site, the **site lock**
(waits up to `--lock-wait` seconds, default 60, `0` = one try, at most
86400; still busy → items `blocked` `site_locked`, and an
[`unlock:` line](#site-unlock)), each step in its own
WP-CLI process as the site's identity and WordPress user (`--user=<ID>`),
each verified by re-reading `wp plugin list`. Each run writes
`~/.apvm/logs/sites/<UTC time>-activate|deactivate.log`.

| Plugin is | `activate` | `deactivate` |
|-----------|------------|--------------|
| not installed | `blocked` (`not_installed`) | `skipped` |
| inactive | activate → boot check | `no-op` |
| active / network-active | `no-op` | deactivate (`--network` when network-active) |
| must-use / drop-in | `blocked` (`unmanaged_plugin`) | same |

- **Boot check** (`activate`, unless `--no-health-check`): after each
  activation `wp option get siteurl` runs with plugins loaded; any
  non-zero exit → `failed` `health_check_failed`. Nothing is rolled back:
  the plugin stays active, and the result prints
  `recover: apvm wp deactivate <slug> -s <site> --no-load (…)`.
- **`--no-load`** (`deactivate`): runs with `--skip-plugins=<name>`, so a
  plugin that breaks WordPress can still be deactivated; its deactivation
  hook does not run. Every plugin sharing that WP-CLI name is skipped too
  (`warn: … --no-load skips every plugin named …`). Without it a broken
  plugin's deactivation fails.
- **Order:** deactivations first, activations in `Requires Plugins` order
  (`activate child parent` activates `parent` first; a cycle is
  `dependency_cycle`; a missing dependency is a `warn:`).
- **Siblings** (BackWPup `backwpup` / `backwpup-pro`, only one runs per
  request): activating one while the other is active **switches** —
  the active one is deactivated first (own process, verified), and is not
  turned back on if the activation or its boot check fails (`switched off,
  not turned back on: …`). A switch asks for confirmation. `--keep-siblings`
  keeps both active (note: `… only one edition runs per request, <slug>
  (WordPress loads it first)`) and is required to activate both in one
  command (else both `blocked` `variant_conflict`; so is `--project
  backwpup` while one is already active). A sibling whose state cannot be
  read blocks the switch (`undetermined`). `deactivate` never touches
  siblings.
- **Multisite:** `--network` on a single site → every item on that site
  `blocked` (`invalid_input`). A network-only plugin (`Network: true`,
  read from the site, or a zip's or build's header) is activated with
  `--network` and verified `active-network` even without the flag.
  `--network` over a plugin active on this site widens it to the network
  (WP-CLI drops the site's own entry); an `active-network` one is a
  no-op, with or without the flag. Siblings on a network (the site list
  is read): switching off a **network-active** sibling switches it off
  network-wide (`switch off backwpup (network)`; if this site also
  activated it on its own, `switch off backwpup` follows; other sites
  that activated it on their own keep it, and the note names them:
  `network-wide but not on site 2 of the network, which activated it on
  its own and keeps it`); a
  **network activation** (`--network`, or network-only) also switches the
  sibling off on every other site that activated it on its own (`switch
  off backwpup on site 2 (<url>)`, `--url`, checked and verified like a
  removal's subsite step; right before the activation; the network is
  read again first: a sibling active again here or on any site stops the
  item, `state_drifted`, nothing activated). Both ask
  `network_switch` (below). `--keep-siblings` (and a restore) keeps them
  all: `backwpup stays active too, on site 2 of the network, where it was
  activated on its own: …`. A sibling site whose URL cannot be passed
  blocks the item (`undetermined`); a failed site-list read fails the
  site (never guessed). A
  `deactivate` of a network-active plugin deactivates it network-wide and
  leaves other sites' own activations alone (only removals clear them,
  below); if the current site also activated it on its own, the item ends
  `failed` showing `active`.
- **Confirmation:** only a switch asks: `Apply N changes on M sites
  (switches an active sibling off)? [y/N]`; one beyond this site asks
  `switches a sibling off beyond this site (network-wide on every site, or
  on other sites of the network)` (`network_switch`). Without a terminal `-y` is
  required (`confirmation_required`, exit 1, after the plan; nothing
  changed); declined → `Aborted. Nothing changed.` (exit 0). `--dry-run`
  never asks: it ends `Dry run: nothing changed (applying asks: …).` and
  exits 1 if an item is blocked or a site failed.

### Output

```
Results
  ✓ single  basic       done     activated · boots
  ✗ single  fatal-load  failed   health_check_failed: WordPress does not boot with the plugin active: exit 1 (…)
      done before it stopped: activated
      stopped at: wp option get siteurl (exit 1): Error: There has been a critical error on this website. …
      recover: apvm wp deactivate fatal-load -s single --no-load (the plugin is not loaded, so its deactivation hook does not run)
  ✗ single  hello2      blocked  not_installed: not installed
1 done, 1 blocked, 1 failed. Log: /home/me/.apvm/logs/sites/2026-12-01T02-15-13Z-activate.log
Error: 2 of 3 items not done
```

Done items list their verified steps (`backwpup switched off · activated ·
boots`, `deactivated (not loaded)`); others `<code>: <message>`, then
what they already changed, the command they stopped at (exit, stderr
excerpt), what the site shows. Site lock warnings follow as `warn:
<site>: …` lines.

### JSON of a change

- dry run: `{schema, operation, dry_run: true, ok, confirmation: [reason]
  | null, sites: [{site, wp_user: {id, login, source} | null, items:
  [{plugin, now: {status, version, variant, variant_known}, disposition,
  code, message, steps: [{action, plugin, network, subsite: {id, url} |
  null, text}], notes: [{kind, message}]}], warnings: [{kind, message}]}],
  failed: [{site, code,
  message}], warnings, log}`;
- result: `{schema, operation, dry_run: false, ok, files_changed, sites:
  [{site, ok, files_changed, wp_user, error: {code, message} | null,
  items: [{plugin, before: {status, version, variant, variant_known},
  outcome, code, message, steps_done: [{step, action,
  plugin, command}], failure: {step, action, plugin, command, exit_code,
  stderr, observed} | null, switched_off, notes, warnings, ownership?}],
  warnings}], warnings, log}` (`before`: what the plugin was, as `now` in the
  dry run; `ownership` only on an item with an ownership check:
  [the object](#json-of-wp-ownership));
- declined: `{schema, operation, dry_run: false, aborted: true, ok:
  true}`.

- `disposition` (dry run): `act` (its `steps` would run), `no-op` (it is
  already so), `skipped` (`message` says why: not installed, already installed,
  `ownership` is `off`), `blocked` (refused: `code`, `message`; `ok: false`).
- `outcome` (result): `done`, `no-op`, `skipped`, `blocked`, `failed`,
  `unknown` (the state after a lost connection or a boot check that did not
  finish is not known; the site's later steps stop).
- Step `action`: `activate`, `reactivate`, `deactivate`, `switch_off`,
  `deactivate_subsite` (with its `subsite`; a sibling's switch there reads
  `switch off <sibling> on site N (<url>)`), `boot_check`, `install`,
  `replace`, `uninstall`, `reset`, `delete`, `check_ownership`,
  `repair_ownership`.
- `confirmation` reasons: `switch`, `network_switch`, `uninstall`, `reset`,
  `delete`, `replace`, `network_restore`.

Every kind of an item's `notes`:

| Kind | Says |
|---|---|
| `switch` | the active sibling is switched off first, and stays off if the activation fails |
| `sibling_stays_active` | both editions stay active; which one runs |
| `shared_data_kept` | the sibling stays active, so the data both use is kept |
| `shared_data_removed` | the sibling is not active, so the data both use is removed |
| `shared_data_unknown` | which of the two cannot be told, and why |
| `variant_replaced` | another variant is installed over this one: from, to |
| `subsite_activations_not_restored` | it is deactivated on sites of the network that had activated it on their own, and not activated there again |

Every kind of `warnings`, by the list it is in:

| In | Kind | Says |
|---|---|---|
| top level | `targets` | about the selected sites: a group without sites, one install twice |
| | `same_install` | sites that are one WordPress install: changed one after the other, once per site |
| | `duplicate_source` | the same package was given more than once: installed once |
| | `version_ignored` | `install`: `--ver` has no effect for this plugin |
| | `default_license_not_used` | `install`: a default license is set, but installs never use it |
| | `config_unreadable` | `install`: the config file cannot be read, so the build will be refused; why is on stderr |
| | `package_symlinks` | `install --zip`, with `file`: entries that are symbolic links |
| | `package_several_plugin_files` | the same: several files have a plugin header; which one is used |
| | `package_ambiguous_variant` | the same: several variants match, so its variant is unknown |
| site, planned | `unmanageable` | `--all` leaves out a plugin that no WP-CLI command can name |
| | `unreadable_rows` | `--all` leaves out plugins whose name WP-CLI could not print |
| | `unknown_status` | `--all` leaves out a plugin whose status this apvm does not know |
| | `nothing_selected` | `--project` or `--all` selects no plugin here |
| | `excluded_not_selected` | an `--exclude` slug that `--all` does not select here |
| | `missing_dependency` | a required plugin is neither active nor activated by this run |
| | `deactivation_cycle` | plugins that require each other: deactivated in the order given |
| | `no_load_skips_others` | `--no-load` also skips other plugins of that name |
| | `network_only_restore` | it was active on this site alone, and is re-activated network-wide |
| site, result only | `stale_lock_removed` | an old site lock was removed before this run took it |
| | `lock_left_in_flight` | the lock stays, as a command may still be running there; it expires after 30 minutes |
| | `lock_may_remain` | taking the lock failed, but it may be there; it expires as above |
| | `lock_release_failed` | the lock could not be released; it expires as above |
| | `lock_vanished` | the lock was gone before its release |
| | `lock_replaced` | the lock is another run's now, and was left alone |
| | `no_checksum_tool` | uploads are checked by size only |
| | `space_unknown` | the free space could not be read, so it was not checked |
| | `sweep_failed`, `sweep_skipped` | old staging directories could not be removed, or were left because others may write there |
| | `staging_cleanup_failed`, `staging_left_in_flight` | this run's staging directory stays: its removal failed, or a command may still be running; a later run removes it |
| item | `command_complained` | the state is as expected, but the command failed or printed errors |
| | `connection_lost` | the connection was lost during a command, and the state is as expected |
| | `boot_notices` | WordPress boots, with PHP notices |
| | `site_url_changed` | WordPress boots, and printed another site URL |
| | `replace_unconfirmed` | same file and version as before, so the replacement cannot be confirmed |
| | `ownership_not_checked` | the site's `ownership` is `off` |
| | `ownership_unsupported` | the server's `find` cannot check it (busybox); the removal went on |
| | `open_to_others` | entries that others may write (`o+w`); never changed |

### Exit codes

| Exit | When |
|------|------|
| 0 | every item `done` / `no-op` / `skipped`; a declined confirmation; a dry run with nothing blocked |
| 1 | any item `blocked` / `failed` / `unknown`, or a site failed (`Error: N of M items not done`); refused input (unknown site/group/server or project, refused slug, unreadable inventory); `confirmation_required` |
| 2 | invalid arguments (clap: no target, no PLUGINS or two forms, a bad `-j` or `--lock-wait`) |

```sh
apvm wp activate -s shop akismet                       # activate, boot check
apvm wp activate -g qa backwpup-pro -y                 # switches backwpup off (confirmed by -y)
apvm wp activate -s shop backwpup backwpup-pro --keep-siblings
apvm wp activate --all-sites --project backwpup --dry-run --json
apvm wp deactivate -s shop fatal-plugin --no-load      # recover a broken site
apvm wp deactivate --server eu-1 --all --exclude akismet --lock-wait 300
```

## `apvm wp uninstall | reset | delete` — remove plugins

```
apvm wp uninstall TARGETS PLUGINS [--allow-file-mods] RUN
apvm wp reset     TARGETS PLUGINS [--activate [--keep-siblings]] [--allow-file-mods] RUN
apvm wp delete    TARGETS PLUGINS [--allow-file-mods] RUN
```

The same flow, lock, output, `--json` and exit codes as
[activate / deactivate](#apvm-wp-activate--deactivate--change-plugins)
(run log `<UTC time>-uninstall|reset|delete.log`). **Two phases:** pass 1
deactivates every active target (own process, verified); pass 2 removes.
The removal runs in a process that did not load the plugin, so its
uninstall routine runs even behind a guard like BackWPup's (WP-CLI's own
`uninstall --deactivate` loads it first, and the guard keeps the data).

| Plugin is | `uninstall` (data + files) | `reset` (data; files kept) | `delete` (files; data kept) |
|-----------|-----------|-------|--------|
| not installed | `skipped` | `blocked` (`not_installed`) | `skipped` |
| inactive | check/repair ownership → `wp plugin uninstall` → absent | `wp plugin uninstall --skip-delete` → inactive [→ activate → boot check] | check/repair ownership → `wp plugin delete` → absent |
| active / network-active | deactivate, then as inactive | deactivate, then as inactive [→ re-activate → boot check] | deactivate, then as inactive |
| must-use / drop-in | `blocked` (`unmanaged_plugin`) | same | same |

- **Confirmation:** always asked (`Apply N changes on M sites (removes
  plugin data and files | removes plugin data and translations (files
  kept) | deletes plugin files (data kept))? [y/N]`); without a terminal
  `-y` is required (`confirmation_required`).
- **`reset` deletes translations:** WP-CLI's `--skip-delete` still
  removes `languages/plugins/<slug>-*.{po,mo,l10n.php,json}`, so `reset`
  is a file change like the others.
- **`DISALLOW_FILE_MODS`:** a site that sets it blocks every item
  (`file_mods_disallowed`) unless `--allow-file-mods`.
- **Multisite:** pass 1 also deactivates the plugin on every other site
  of the network that activated it on its own (`deactivate on site 2
  (http://multi.test/sub1/)`: `wp --url=<that site> plugin deactivate`,
  after the network deactivation), and on the current site when it is
  network-active and also in the site's own list. The site list and each
  site's own activations are read from the database (one query per site)
  before the plan; each such step first checks that its URL loads that
  very site and that the plugin is still active there (else `undetermined`
  / `state_drifted`), and is verified by the same read. A site whose URL
  cannot be passed blocks the item (`undetermined`). Right before the
  removal (uninstall, reset, delete, a reinstall's uninstall) the site
  list is read again: a site that activated the plugin since the plan
  stops the item (`state_drifted`: `site 2 of the network activated
  '<slug>' on its own, so nothing was removed`; a failed read stops it
  with the read's code), so no subsite keeps a plugin whose files or data
  are gone. One lock keep's round trip remains between that read and the
  command (a site activating it then is not seen): closing it needs a
  remote-side guard. `reset --activate` notes the sites it does not re-activate
  (`subsite_activations_not_restored`). Known limits: a plugin
  network-active on another network of a multi-network install is not
  seen; each read queries every site of the network once (one query per
  site), and runs before and after each subsite step, so N subsite steps
  on a network of N sites make about N² queries (slow on large networks);
  a read over 8 MiB (about 100,000 own activations) fails
  (`wp_command_failed`).
- **Ownership before removal** (`uninstall`, `delete`, not `reset`; site
  `ownership` `mirror`/`check`): every entry of the plugin folder must
  have the plugins directory's owner and group. **At plan time** a
  read-only owner pre-check blocks an item whose folder another account
  owns (`blocked` `ownership_unfixable`, shown by `--dry-run` too):
  nothing of it runs, so an active plugin is never deactivated for a
  removal that cannot succeed. A foreign owner is never changed (apvm runs
  no root `chown`); the message holds the gated command an administrator
  can review and run (`l=$(find … ! -type d -links +1 -print) && test -z
  "$l" && chown -R -P -h -- +U:+G …`). Right before the removal the check
  runs again: a wrong group is repaired without root (`chgrp`, policy
  `mirror`); a foreign owner found then is still `ownership_unfixable`. A
  server whose `find` cannot check owners skips both checks (a warning).
- **Siblings** (BackWPup `backwpup` / `backwpup-pro`, shared data): each
  is removed independently; the plan notes `<sibling> stays active, so
  the data both use is kept` / `<sibling> is not active, so the data both
  use is removed` / `whether the data shared with <sibling> is kept
  cannot be told: …`. Removing both in one run deactivates both first, so
  both cleanups run; a failed deactivation of one stops the other's
  uninstall/reset in that run. `delete` runs no routine and never depends
  on a sibling.
- **`reset --activate`:** an active plugin is re-activated (restored); an
  inactive one next to an active sibling switches the sibling off right
  before its activation (asks first) unless `--keep-siblings`; resetting
  both siblings with `--activate` while either is inactive needs
  `--keep-siblings` (else `variant_conflict`). `--keep-siblings` needs
  `--activate` (clap, exit 2).
- Results: `✓ single  backwpup  done  deactivated · uninstalled` (`data
  reset`, `files deleted`, `re-activated · boots`); `--json` step actions
  `uninstall`, `reset`, `delete`, `check_ownership`, `repair_ownership`,
  `reactivate`; [note kinds](#json-of-a-change) `shared_data_*`.

```sh
apvm wp uninstall -g qa backwpup-pro --dry-run      # the plan, data note included
apvm wp uninstall -s shop backwpup backwpup-pro -y  # both cleanups run
apvm wp reset -s shop backwpup --activate -y        # fresh data, active again
apvm wp reset -s shop backwpup-pro --activate --keep-siblings -y
apvm wp delete --all-sites --project backwpup -y    # files only
apvm wp uninstall -s locked-site akismet --allow-file-mods -y
```

## `apvm wp install` — install plugin zips and apvm builds

```
apvm wp install TARGETS SOURCES [--if-installed fail|skip|replace|reinstall | --force]
                [--activate [--network] [--keep-siblings]] [--no-health-check]
                [--allow-file-mods] RUN
SOURCES (at least one): [<PLUGIN> <GIT_REF> [--variants <V>[,<V>]] [-v|--ver <VERSION>] [--no-cache]
                         [--repo <DIR> [--uncommitted] | --from-repo <OWNER/REPO>] [--trust-fork]
                         [--license <NAME> | --no-license] [--container | --no-container]
                         [--build-timeout <SECS>] [--build-step-timeout <SECS>]]
                        [--zip <FILE>]…
```

The same flow, lock, output, `--json` and exit codes as
[activate / deactivate](#apvm-wp-activate--deactivate--change-plugins)
(run log `<UTC time>-install.log`). The plugins are the sources' (no
PLUGINS group): the zips', then the build's.

- **A build** (`<PLUGIN> <GIT_REF>`: the plugin and reference of `apvm
  build`, PR/branch/tag/commit/`release:`; `--ver`, `--no-cache` as
  there; one build per command, combinable with zips). `--variants` is
  **required** for a plugin with several (BackWPup: `free`, `pro-de`,
  `pro-en`; no builder default, never a silent choice); `free,pro-en`
  installs both side by side from one build; `pro-de,pro-en` is
  `variant_conflict` (one slug); a variant the plugin lacks, or variants
  for a plugin without them, is `invalid_input`, as is a `--ver` the
  build would refuse (`--ver '<v>' must use letters, digits, '.', '_',
  '+' or '-' (max 64 characters)`; `<v>` cut to its first 64 characters
  (`…` marks a cut), then escaped; one with `+apvm-` in it, in upper or
  lower case: `--ver '<v>' is reserved: '+apvm-' marks what apvm itself
  keeps in its cache`). These are checked before
  any site is reached (exit 1), from apvm's registry alone (no
  token, cache or `gh`; of the config only whether to build in a container, below), as is a `--zip` whose slug the build installs
  too (`variant_conflict`, naming the zip and the build); a `<PLUGIN>`
  ending in `.zip` is refused by clap with `did you mean --zip <FILE>?`.
  The output starts with `Source   backwpup free,pro-en · PR #123[ ·
  version 9.99.99] (built after confirmation; cache used when possible |
  cache bypassed)` (read unresolved: `pr:N` reads `PR #N`; a bare `N` or
  `#N`, a PR first and else a branch of that name, reads `PR #N or branch
  N`; other references as typed); the plan installs the slugs the builder
  declares (`install free → …`). The build runs **after the
  confirmation**, and only when some site runs a step: `--dry-run` never
  builds, nor a run whose items are all skipped or blocked (reported as
  planned); only then are the token resolved and the
  cache opened. It is shown like `apvm build` (`Building …`, a spinner or,
  with `--verbose`, every command; `Reference: …`; `Build complete: …`,
  `Commit:`, `Version:`, `Artifacts:`, `Source: all from cache | all
  built | all downloaded | …`; on stderr with `--json`), cache-aware,
  into a private temp dir removed after the apply. Each built zip is
  inspected and must install to its declared slug and variant. A build
  that fails changes nothing (`build_failed`, exit 1; `build_timed_out`
  when a step took longer than `--build-step-timeout <SECS>` (default 1800:
  30 min) or the whole build longer than `--build-timeout <SECS>` (default
  3600: 1 h): it was stopped, its processes killed. Both take 1 to 86400
  (24 h; no "off") and need `<PLUGIN>`; they limit the build and opening the
  `--repo` clone, never the work on the sites. Waiting for an identical
  build counts: at most a quarter of `--build-timeout`, or
  `--build-step-timeout` if shorter (15 min by default). A yes to `[y/N]`
  starts the build with full limits. `advice: raise the limit with
  --build-step-timeout <SECS>` (or `--build-timeout`) on stderr, a `hint`
  notice with `--json`, names the one reached (none at 24 h); `invalid_input` for
  a missing branch, tag or commit, an unknown release, a missing token, an
  unreadable config file, …; `not_approved` for code not approved: a fork
  PR, a clone or a repository, below). Ctrl-C ends apvm at once, as for any
  command (no site is locked or staged during the build); a temp dir it
  leaves behind is removed by a later build once a day old (only this
  user's `0700` `apvm-deploy-*` directories no run still holds locked,
  links never followed). Later, during an upload or a step, the site's lock and
  the staging folder stay: [how to go on](#after-ctrl-c). If
  binding the built packages adds a
  confirmation reason (`network_restore`, `network_switch`), it asks again (no terminal:
  `confirmation_required`; `-y` applies). The run log records `build:
  project <p> ref '<ref>' variants <v,…|-> version '<v>'|- no-cache
  <yes|no>[ approval any][ local '<root>'[ +uncommitted]][ repo '<o/r>'][ build-timeout
  <T>][ build-step-timeout <T>][ license '<name>'][ container yes|unless-release|unknown]` (a limit only when it is not the default,
  `<T>` as in `2 h`, `90 min`, `3 s`; typed text
  quoted, a `'` inside written `'\''`, as for the zip's file), `advice: This
  system builds with PHP …` (or `advice: <plugin> supports PHP …`) when `apvm build`
  would warn of the system's PHP (it is on stderr too; `--json`: notice `php_differs`),
  `advice: Safer: add --container …`, `advice: To build with PHP …` or `advice: On Windows …` when it
  [recommends a container](../SKILL.md#in-a-container---container) (notice `container_advice`; what the
  question said too), and a run that fails before its report (a refused plan, a
  failed build, no confirmation) ends its log with
  `failed: <code>: <message>` and prints `Log: <path>` on stderr. A
  private repository (BackWPup) needs a GitHub token (`GITHUB_TOKEN`,
  `GH_TOKEN`, `gh`, or the config's).
  **Fork PRs:** a fork PR not owned by the registry owner asks as `apvm
  build` does (`⚠  PR #N comes from a fork (owner/repo), not from
  <owner/repo>.` … `Commit: <sha7>` `Build it? [y/N]`, default No) when
  the build starts: after the plan's confirmation, before any site is
  locked or changed, only when stdin and stderr are terminals (with
  `--json` on stderr; stdout stays the JSON document). `--trust-fork`
  (needs `<PLUGIN>`) builds it without asking; `-y` answers the plan's
  question, never this one. A yes approves that commit only (moved since:
  `PR #N changed since you approved it …`, not asked again). Declined:
  `PR #N is from a fork and was not approved; nothing was built`; no
  terminal: `PR #N is from a fork; re-run with --trust-fork to build it`;
  both `not_approved`, exit 1, nothing changed, the run log ending
  `failed: not_approved: …`. A yes adds `build approved: commit <sha7>`
  to the run log before any of that code runs (the `build:` line has ` approval any` with
  `--trust-fork`).
  **Local clones (`--repo <DIR> [--uncommitted]`, need `<PLUGIN>`):**
  `apvm build --repo`'s meaning ([refs](git-refs.md#local-repository-refs---repo)):
  `<GIT_REF>` resolved in the clone, never cached (`--no-cache` accepted,
  redundant). The clone is opened first, before the zips, the inventory
  or any site (relative to the CWD; any directory inside it: its root is
  used): one that is no usable repository is `invalid_input`, exit 1,
  nothing reached, `--dry-run` included (which opens it and builds
  nothing); one not opened within `--build-step-timeout` (or
  `--build-timeout`, if shorter) is `build_timed_out`, nothing reached
  either, with `advice: the --repo directory did not answer in time; check
  its disk or network mount` before the line that names the option. The output
  starts with `Source   wp-rocket · HEAD (local: /src/wp-rocket[, +
  uncommitted changes]; built after confirmation; not cached)` (the root
  escaped); `Reference:` and `Build complete:` end
  ` (local: …)`, `Source: not cached (local build)`; the run log's
  `build:` line has ` local '<root>'[ +uncommitted]`. An untrusted clone
  asks as a fork PR does (`⚠  <root> is not a repository of <owner> on
  github.com …`; no terminal: `Local repository '<root>' <reason>;
  re-run with --trust-fork to build it`; declined: `… was not approved;
  nothing was built`; all `not_approved`). `--uncommitted` on a ref that
  is not `HEAD`'s commit is `invalid_input` (when the build starts).
  **Other GitHub repositories (`--from-repo <OWNER/REPO>`, needs
  `<PLUGIN>`, conflicts with `--repo`):** `apvm build --from-repo`'s
  meaning ([refs](git-refs.md#other-github-repositories---from-repo)):
  `<GIT_REF>` resolved in that repository (e.g. an advisory fork's PR),
  never cached. A `release:` ref is `invalid_input` before the inventory
  or any site (`--dry-run` included). The output starts with `Source
  wp-rocket · PR #3 (repo: <o/r>; built after confirmation; not cached)`;
  `Reference:` ends ` (repo: <o/r as typed>)`, `Build complete:` ` (repo:
  <canonical>)`, `Source: not cached (other repository)`; the run log's
  `build:` line has ` repo '<o/r>'`. A repository of the registry
  owner is trusted; another owner's asks as a fork PR does (`⚠  This
  build uses code from <o/r>, not from <registry>.` …; no terminal:
  `Repository <o/r> is not <registry>'s own code; re-run with
  --trust-fork to build it`; declined: `Code from <o/r> was not approved;
  nothing was built (…)`; moved since the yes: `Repository <o/r> changed
  since you approved it …`; all `not_approved`). Not found (or a private
  one the token can't read), the registry repository itself, or a
  checkout without the plugin: `invalid_input` when the build starts.
  Code on another remote: clone it and install with `--repo`
  ([recipe](git-refs.md#building-from-other-sources)).
  **In a container (`--container`, `--no-container`, need `<PLUGIN>`):** as
  `apvm build` ([what it does and protects](../SKILL.md#in-a-container---container)),
  config `container` and `container-engine` included, read before the plan. An unreadable
  file does not stop the plan or `--dry-run`, but the build (`invalid_input`), with
  `--no-container` too: `warn  the build will be refused until the config file is repaired, …:
  <why>` comes before the plan (`--json`: `config_unreadable`), and
  without either option the `Source` line ends with `; not known whether in a container)`, the
  log's `build:` line with ` container unknown`. Else the
  `Source` line ends with `; in a container)`, or `; in a container unless it is a
  release)` for a version such as `backwpup 5.6.8`, which is only downloaded if it is one;
  `release:…` says nothing of a container and uses none. The run log's `build:` line ends
  with ` container yes` or ` container unless-release`. Refused before any site (exit 1):
  `--container` where apvm runs in a container itself (`container_unavailable`). For BackWPup's
  private libraries, and what untrusted code of it is asked and warned about, see there. Docker or
  Podman is asked when the build starts, so not for `--dry-run` nor a cached build; when it
  cannot be used, the texts are `apvm build`'s, the line `Or use --no-container: …` for
  trusted code included, and no site is locked or changed. Ctrl-C ends the container too.
  **WP Rocket with its license (`--license <NAME>`, needs `<PLUGIN>`):** the
  zip installed has the [stored license](../SKILL.md#apvm-license-subcmd)'s
  email and key, from any source above; the cache never gets them. Before the
  inventory or any site (`--dry-run` included), `invalid_input`: an unknown
  name or an unusable license file; anything typed that contains a stored key
  (plugin, reference, `--ver`, `--variants`, `--repo`, `--from-repo`, `--zip`
  and site, group and server ids; never repeated); a plugin other than
  `wp-rocket`; a temporary directory inside the cache. The output starts with
  `Source   wp-rocket · develop (built after confirmation; cache used when
  possible; license reseller)`, the summary has `License: reseller`, the run
  log's `build:` line has ` license 'reseller'`; the key and email are nowhere.
  The zip's SHA-256, from which the key could be guessed, is only in the message
  of an `upload_corrupted`.
  The zip is removed here and on the server at the end. After Ctrl-C or a kill
  it can stay, key included, on both: in `apvm-deploy-*` in this machine's
  temporary directory, only yours to read, until a build installed 24 h or more
  later removes it (on Windows until you delete it); and on the server in
  `<remote_tmp_dir>/apvm.XXXXXXXXXX`, only for the plugin files' owner to read,
  until an install on that site 24 h or more later.
  **A default license (`apvm license default`) is never used:** it could replace or switch off a site's
  own. When one is set, an install of `wp-rocket` without a license warns:
  `warn  the default license is not used for installs: pass --license <NAME> …`.
  `--no-license` (needs `<PLUGIN>`) silences it.
  What WP Rocket does with a license in the zip:

  | On the site | Result |
  |---|---|
  | `WP_ROCKET_KEY`, `WP_ROCKET_EMAIL` in `wp-config.php` | they win over the zip's |
  | no license yet; WP Rocket is new there or changes version | checked on the first admin page, then saved; the file is deleted (not on multisite) |
  | no license yet, same version (`--force`, often a PR's build) | **unlicensed** until WP Rocket's settings are saved (*Validate License*): no admin page checks the key |
  | a license, new version, same email | the file is deleted and the **old key stays** |
  | a license, new version, other email | the new license is taken over |
  | a license, same version, same email | the zip's key is used at once, unchecked; the file stays, and the saved key is still the old one |
  | a license, same version, other email | **unlicensed** until WP Rocket's settings are saved |

  To switch licenses, or to have the key checked over the same version, use
  `--if-installed reinstall`: it deletes WP Rocket's data, the old license
  included. On a multisite only that of the site in the inventory: the other
  sites keep their saved license, and the rows above hold for each.

- **Zips first, locally:** each `--zip` (repeatable, in order) must be a
  regular `*.zip` file ≤ 256 MiB with exactly one top-level folder (the
  slug) holding a PHP file with a `Plugin Name` header; bomb limits,
  ambiguous archives, encrypted entries and unsafe paths are refused. A
  refused zip stops the command before any site is reached (`Error:
  invalid plugin package '<file>': <rule>`, exit 1, `package_invalid`).
  The output starts with `Packages` (a `PLUGIN VARIANT VERSION FILE`
  table: variant `—` without variants, `?` when BackWPup Pro's edition
  cannot be told; version `?` without a `Version` header) and `warn:
  <file>: …` lines (symlink entries, several headered files, ambiguous
  variant). With `--json` those warnings go to stderr and into the
  document's top-level `warnings` (kinds `package_*`, with a `file` field;
  in [`notices`](json.md#notices) when the run fails before its report).
  The run log lists each package (`package <n>: --zip
  '<file>' slug … variant … version … size … sha256 …`).
- **Per site** (under its lock): every package is uploaded once to a
  private staging directory (`<remote_tmp_dir>/apvm.XXXXXXXXXX`, `0700`,
  as the identity) and verified **before the site's first step**
  (SHA-256 with the server's `sha256sum`/`shasum`/`openssl`; size only,
  with a `no_checksum_tool` warning, when it has none); free space is
  checked first (`insufficient_space`); a mismatch is `upload_corrupted`.
  The upload is hashed as it streams: a zip changed since its inspection
  fails it (`package_invalid`: `changed after it was inspected`), so a
  size-only check never lets an uninspected zip through.
  A package that cannot be staged blocks only its items, before anything
  runs. Then `wp plugin install <staged> [--force]` (never `--activate`),
  verified (main file and version as the zip's), the folder owned like
  the plugins directory, `--activate`'s activations in `Requires Plugins`
  order with a boot check each. The staging directory is removed at the
  end (else a warning; a later run's sweep removes it after 24 h).

| Plugin is | `fail` (default) | `skip` | `replace` / `--force` | `reinstall` |
|-----------|------------------|--------|-----------------------|-------------|
| not installed | install | install | install | install |
| inactive | `blocked` (`already_installed`) | `skipped` | `install --force` (files replaced, data kept) | uninstall → install |
| active | `blocked` | `skipped` | `install --force`, stays active (no activation hook) | deactivate → uninstall → install → re-activate |

- **Requirements:** a zip whose `Requires PHP` / `Requires at least` is
  above the site's is `blocked` (`requirements_unmet`: `the package
  requires PHP '99.0' (the site runs '8.4.26'), so WordPress would refuse
  it`) under every policy, so a reinstall never removes the plugin first.
- **`DISALLOW_FILE_MODS`:** blocks every item (`file_mods_disallowed`)
  unless `--allow-file-mods`, at plan time and again before staging.
- **Siblings** (`backwpup` / `backwpup-pro`): `--activate` next to an
  active sibling switches it off first (asks) unless `--keep-siblings`.
  The plan reads the variant of an installed plugin it replaces (its
  marker, as the identity, one script per site; unknown, with a warning,
  when the check cannot tell), so replacing one edition with another
  shows `pro-de 5.7.6 · active` and notes `replaces pro-de 5.7.6 →
  pro-en 5.7.7`.
- **Repeats:** two different zips of one slug are both `blocked`
  `variant_conflict` (`several sources install this slug (variants
  pro-de, pro-en)`, or the files and versions when no variant tells them
  apart): pass only one of them. The same zip given several times is
  installed once (one `duplicate_source` warning: `given 3 times`).
- **Confirmation:** a fresh install asks nothing; `replace` (`replaces
  plugin files`), `reinstall` (`removes plugin data and files`) and a
  switch ask first (`-y` without a terminal). A confirmed plan that
  gains a reason once its packages are bound is asked again (same rules).
- **Multisite:** a network-only package (`Network: true`) is activated
  with `--network`. A `reinstall` deactivates it on the other sites that
  activated it on their own (as `uninstall`) and does not activate it
  there again (note `subsite_activations_not_restored`); restoring a
  plugin that was active on this site alone from a network-only package
  re-activates it network-wide: warning `network_only_restore` and the
  confirmation reason `re-activates a plugin network-wide`; a network-only
  family member's activation switches the sibling off on the sites that
  activated it (`network_switch`, as `activate`). `--activate --network`
  over a plugin active on this site alone widens it to the network under
  `replace` (an activation added) and `reinstall` (activated network-wide
  on request instead of restored on this site), with the sibling switches
  of `activate --network`. A build's header is
  known only once built, so these reasons can appear after the first
  question: the changed plan is shown (`The plan changed once its
  packages were ready (…):`) and asked again.
- Plan actions name what each install brings: `install 1.2.0 → check/repair
  ownership → activate → boot check`, `replace files pro-de 5.7.6 → pro-en
  5.7.7 (data kept, stays active)`. Results: `✓ shop  child  done
  installed 1.2.0 · activated · boots`, `✓ blog  backwpup-pro  done
  replaced pro-de 5.7.6 → pro-en 5.7.7 · active` (`active`: a replace
  kept it active); a replace that
  leaves the same file and version is `done` with `warn: the installed
  file and version are unchanged, so the replacement cannot be
  confirmed`. `--json`: step actions `install`, `replace`;
  [every warning kind](#json-of-a-change).

```sh
apvm wp install -g qa backwpup 123 --variants pro-en --activate --force   # build PR 123, then install
apvm wp install -s shop imagify release:latest-stable --dry-run           # plan only, nothing built
apvm wp install -g qa --zip ./child.zip --zip ./parent.zip --activate   # parent activated first
apvm wp install -s shop --zip backwpup-pro.zip --force -y               # replace files, data kept
apvm wp install --all-sites --zip akismet.zip --if-installed skip --dry-run
apvm wp install -s shop --zip my-plugin.zip --if-installed reinstall --activate -y
```

## `apvm wp ownership` — owner, group and group bits

```
apvm wp ownership TARGETS PLUGINS [--fix] RUN
PLUGINS: <SLUG>… | --project <NAME> | --all [--exclude <SLUG>[,<SLUG>…]]   (exactly one)
RUN:     [--dry-run] [-y|--yes] [-j|--jobs <N>] [--lock-wait <SECS>]
```

The flow of `activate | deactivate` (plan, site lock, report, run log
`<time>-ownership.log`); nothing asks for a confirmation (`-y` is accepted
and does nothing). Every entry of
the plugin's folder (or its single file) must have the plugins
directory's owner `U` and group `G`; directories its group bits (and
setgid when it has it), files its group read/write bits. Bits are only
added; "other" bits are never touched; `o+w` entries are a `warn:` (the
item's `open_to_others` warning on a clean check, a line under the row
otherwise). The
check runs as the identity, by numeric id; an unreadable subtree counts
as mismatched, never clean.

| Site `ownership` | Without `--fix` | `--fix` |
|------------------|-----------------|---------|
| `mirror` (default) | report | repair as the identity |
| `check` | report | report |
| `off` | `skipped` (`not checked: the site's ownership policy is off`; no connection at apply, no lock; exit 0, so gate on `wp status --ownership`, which exits 3) | same |
| `mirror-root` (deprecated) | as `mirror`; a `note:` says so | same |

- **Repairs** (each once, re-checked after, as the identity, **never as
  root**): `chgrp -R -h -- +G T` when every entry is `U`'s and only the
  group differs; `find T -type d|f -exec chmod g+… {} +` for the kinds
  missing bits.
- **Still mismatched** (a foreign owner always is; a root identity,
  `--allow-root`, never repairs): `failed` `ownership_unfixable`, nothing
  changed by apvm, with the commands an administrator can review and run
  as root: one gated `l=$(find T ! -type d -links +1 -print) && test -z
  "$l" && chown -R -P -h -- +U:+G T` for a foreign owner (it stops when
  `find` fails or finds a multi-linked file), else `chgrp -R -h -- +G T`;
  then the `chmod`s. They act by name, so they are safe only while no
  process of another account can write there (the precaution). A server
  whose `find` has no `-uid` (busybox) gets no commands, but the advice
  to install GNU findutils and coreutils.

### Output

```
Results
  ✓ ftpsite  backwpup-pro  done    ownership repaired
      repaired: sudo -n -u 'ftpuser' -g 'www-data' -- chgrp -R -h -- +33 '/home/ftpuser/public_html/wp-content/plugins/backwpup-pro'
  ✓ shop     akismet       done    ownership matches (uid 33, gid 33, directories g+rwxs, files g+rw)
  ✗ blog     akismet       failed  ownership_unfixable: the ownership of '/var/www/blog/wp-content/plugins/akismet' does not match: 4 entries not owned by uid 33: …
      found: 4 entries not owned by uid 33: …
      run as root: l=$(find '/var/www/blog/wp-content/plugins/akismet' ! -type d -links +1 -print) && test -z "$l" && chown -R -P -h -- +33:+33 '/var/www/blog/wp-content/plugins/akismet'
      precaution: apvm never runs this as root; review it, then run it as root only while no process of another account can write there: stop PHP-FPM or the web server, cron/WP-Cron, and FTP/SFTP sessions of the site's users
2 done, 1 failed. Log: …
```

Lines under an item: `repaired:` / `repair failed:` per repair sent;
`found:` per kind still mismatched; `not repaired: check only (…)`
without `--fix` or under `check`; `warn:` (`o+w` entries); `advice:` (busybox); `run as root:` per
administrator command, then `precaution:`; `note:` for `mirror-root`.
Other commands' ownership checks (before a removal, after an install)
show the same lines.

### JSON of `wp ownership`

The lifecycle result document; each checked item has:

```json
"ownership": {
  "entry": "/var/www/blog/wp-content/plugins/akismet",
  "expected": {"uid": 33, "gid": 33, "dir_bits": "2070", "file_bits": "0060"},
  "findings": {
    "owner": {"count": 4, "entries": ["…"], "error": null, "unsupported": false},
    "group": {"count": 0, "entries": [], "error": null, "unsupported": false},
    "dirs": {"count": 0, …}, "files": {"count": 0, …}, "open": {"count": 0, …}
  },
  "repairs": [{"rung": "chgrp", "command": "…", "exit_code": 0, "error": null}],
  "repair_allowed": true,
  "mirror_root": false,
  "commands": ["l=$(find '…' ! -type d -links +1 -print) && test -z \"$l\" && chown -R -P -h -- +33:+33 '…'"],
  "precaution": "apvm never runs this as root; review it, then run it as root only while …"
}
```

`dirs`/`files`/`open` are `null` for an owner/group check (before a
removal); `precaution` is `null` without commands; `error` says why a
listing cannot be trusted; `unsupported` marks busybox `find`.

### Exit codes

As `activate | deactivate`: 0 every item `done` / `no-op` / `skipped`; 1
any item not done (`ownership_unfixable`, `site_locked`, …), a failed
site, refused input; 2 clap errors.

```sh
apvm wp ownership -g qa --project backwpup             # report only
apvm wp ownership -s ftpsite backwpup-pro --fix        # repair as ftpuser
apvm wp ownership --all-sites --all --fix --dry-run --json
```

## `apvm wp run` — any WP-CLI command

```
apvm wp run TARGETS [--timeout <SECS>] [-y|--yes] [-j|--jobs <N>] [--lock-wait <SECS>] -- <WP-CLI ARGS>…
```

Runs **one** WP-CLI command on each site. Everything after `--` is
WP-CLI's, taken verbatim (`-y`, `--json` there are WP-CLI's, not apvm's):
each argument is a quoted word of a script fed on stdin, so quotes,
backslashes, newlines, `$()`, `;` arrive as typed; no shell reads them.
Per site: probe (all targets first; sites of one install share its lock,
`warn: … are one WordPress install`), the **site lock** (`--lock-wait`,
default 60; busy → `site_locked` and an [`unlock:` line](#site-unlock)), then the command as the site's
identity with apvm's `--path`, the site's `--url` and its WordPress user
(`--user=<ID>`, unless the arguments carry `--user=…` or the site has
`wp_user: false`; none found → it runs without one, `warn: … no WordPress
user …`). Never retried. `--timeout` 1–1500 s (default: the site's
command timeout; a longer site setting is used as 1500 with a `warn:`).
A lost or timed-out call leaves the lock to expire (30 min). Each run
writes `~/.apvm/logs/sites/<UTC time>-run.log` (mode `0600`), which keeps
WP-CLI's arguments and output verbatim: a secret typed in the command or
printed by it ends up there too.

- **Refused before connecting** (`invalid_input`, `<WP-CLI ARGS>[<i>]: …`):
  an argument over 131071 bytes (Linux's per-argument limit) or arguments
  over 1 MiB together;
  WP-CLI global parameters except `--url=…` (a valid site URL),
  `--skip-plugins[=…]`, `--skip-themes[=…]`, `--user=…`, `--format=…`,
  `--debug[=…]`, `--quiet`; so `--exec`, `--require`, `--path`, `--ssh`,
  `--http`, `--allow-root`, `--prompt`, `--context`, `--no-…` forms, a
  leading `@alias`, anywhere (after a WP-CLI `--` too). Commands `shell`,
  `db cli|connect`, `server`, `cli update`, `package …`, editors (`post
  edit`, `config edit`, `--edit`), `plugin uninstall --deactivate`,
  `plugin deactivate --uninstall` (use `apvm wp uninstall`).
- **Read-only** (run without asking): `plugin list|get|status|is-installed|
  is-active|path`, `theme list|get|status`, `option get|list|pluck`, `core
  version|is-installed|check-update|verify-checksums`, `config
  get|list|has`, `user list|get`, `post list|get`, `post meta get|list`,
  `term list|get`, `comment list|get|count`, `site list`, `cron event
  list`, `cron schedule list`, `db size|tables`, `transient get`, `rewrite
  list`, `role list`, `language core|plugin|theme list`, `cli
  version|info`, `help`, `search-replace … --dry-run` without
  `--export`/`--log`. **Everything else may write**, `eval` included.
- **Confirmation** (may-write): `Run `wp cache flush` on 2 sites: shop,
  blog (may write)? [y/N]` on stderr (at most 10 ids, then `and N more`);
  `eval`/`eval-file` say `(runs arbitrary PHP as the site's owner: it may
  change anything)`. A word that is empty or holds whitespace, a quote or
  a backslash is shown in single quotes (`wp option update blogname 'My
  Blog'`; `\` doubled, whitespace other than a space as `\u{a0}`).
  Sites that are one WordPress install get their `warn:` before the
  question (or the refusal), not again after the run.
  Without a terminal `-y` is required (`confirmation_required`; nothing
  ran). Declined → `Aborted. Nothing changed.` (exit 0; `--json`: the
  aborted document). The classifier is a guard against mistakes, not a
  sandbox: arguments are taken verbatim, so `-- plugin delete x` deletes.

### Output

- **One site:** WP-CLI's stdout and stderr byte for byte (not escaped),
  then any warnings on stderr as apvm's `warn  <site>: …` lines; progress
  only on a terminal. apvm exits with WP-CLI's status (`apvm wp run -s
  shop -- plugin is-active x && …`). When apvm could not run it, or did
  not see it end: `Error: <site>: <code>: …` + `diagnose:`, exit 255.
- **Several sites:** one block per site on stdout, every byte from the
  site escaped (`\u{1b}`; tabs kept), then the run's `warn:` lines (a
  same-install warning once, after the probes) and the summary:

```
── single · exit 0 · as admin (#1, picked)
  | http://single.test
── blog · exit 1
  ! Error: The 'hello' plugin is not active.
── plainsite · not run
  ✗ sudo_password_required: sudo asks 'plain' for a password …
    diagnose: apvm site test plainsite
1 exited 0, 1 exited non-zero, 1 not run. Log: /home/me/.apvm/logs/sites/2026-12-01T04-25-33Z-run.log
Error: 1 of 3 sites exited non-zero; 1 of 3 sites not run
```

`  | ` = stdout, `  ! ` = stderr, `  … stdout was cut at the transport's
limit` (8 MiB stdout, 1 MiB stderr), `  warn:` = the site's warnings.

### JSON of `wp run`

`{schema, operation: "run", command: [arg], classification:
"read-only"|"may-write", ok, exit, sites: [{site, exit, ok, stdout,
stderr, truncated, elapsed_ms, wp_user: {id, login, source} | null, error:
{code, message} | null, warnings: [{kind, message}]}], warnings: [{kind,
message}], log}` (any number of sites; `stdout`/`stderr` raw text, `null`
when it did not run; invalid UTF-8 as U+FFFD). `truncated`: a stream was
cut. Declined: `{schema, operation: "run", aborted: true, ok: true}`.

Every kind of a site's `warnings`: `output_cut` (which stream was cut),
`wp_user_missing` (it ran without a WordPress user), `timeout_clamped` (the
site's timeout is longer than a `wp run` may take: the time used),
`stale_lock_removed` and the `lock_*` of [a change](#json-of-a-change). At the
top level: `targets`, `same_install`, as there.

### Exit codes

| Exit | One site | Several sites |
|------|----------|---------------|
| 0 | WP-CLI exited 0; declined | every site exited 0; declined |
| 1–254 | WP-CLI's own status (its 255 arrives as 254) | 1: a site exited non-zero or did not run; refused input; `confirmation_required` |
| 255 | apvm could not run it: refused arguments, unknown site, unreadable inventory, SSH, probe, lock, `confirmation_required`; or did not see it end: a timeout or a lost connection (`timeout`, `ssh_connection_lost`), where the command may have run in part and its outcome is unknown | — |
| 2 | clap: no target, no `--`, nothing after it, a bad `--timeout`/`-j`/`--lock-wait` | same |

```sh
apvm wp run -s shop -- option get siteurl                 # raw output, WP-CLI's exit code
apvm wp run -s shop -- plugin is-active akismet && echo active
apvm wp run -g qa --json -- plugin list --format=json     # apvm flags before --, WP-CLI's after
apvm wp run -g qa -y -- cache flush                       # may write: -y without a terminal
apvm wp run -s shop -y --timeout 600 -- eval 'echo get_bloginfo("name");'
```

## Run logs

Every `apvm wp` run writes `~/.apvm/logs/sites/<UTC time>-<command>.log`
(`2026-12-01T10-22-31Z-install.log`; a later run of the same command in
the same second gets `-2`, `-3`, … up to `-100`), mode `0600`, in a `0700`
directory; the newest 50 are kept. Each holds the targets, every site's
steps, the remote commands with their exit status and output (at most
4 KiB each, escaped; `wp run` keeps WP-CLI's arguments and output
verbatim, so a secret in them lands there too), warnings and results.
Each pass over the sites (one per phase: a change probes and plans, then
applies; `wp run` probes, then runs) opens with `pass: N site(s): <ids>`
and closes with `pass: N done, N failed` (that pass's sites, not the
run's result). An install writes `build started` where its build starts, then
an approval given at the prompt, before that code runs; `advice: …` lines
follow only when the build ended. A change that ends before it applies ends its
log with `dry run: nothing changed`, `declined: nothing changed` or
`failed: …`; one that applied, with a second closing `pass:` line. Without
any of these it was interrupted, or still works: with `build started` in the
build or at a question after it, else while it planned or at the plan's
question; in a second pass, while it applied. Every report
names its log (`Log: <path>`, `"log"` in `--json`); a run that fails
before its report ends the log with `failed: <code>: <message>` and
prints `Log: <path>` on stderr. A log that cannot be written is a `warn`
line; the run goes on. `HOME` decides where `~/.apvm` is.

## All exit codes

| Exit | Inventory commands, `site test`, `server test` | `wp list` | `wp status`, `is-installed`, `is-active` | `wp install`, `activate`, `deactivate`, `uninstall`, `reset`, `delete`, `ownership` | `wp run` |
|------|-----|-----|-----|-----|-----|
| 0 | done; every test passed; declined removal | every site listed | every check met (plain query: everything read) | every item done, no-op or skipped; declined (`Aborted. Nothing changed.`) | one site: WP-CLI exited 0; several: all did; declined |
| 1 | refused input, unknown id, invalid inventory, a failed test, no terminal without `-y` | a site could not be listed; refused input | a check **definitively not met** (only that) | anything blocked, failed or unknown; a site that failed its preflight; refused input; `confirmation_required`; a dry run with anything blocked | several sites: one exited non-zero or did not run; refused input; `confirmation_required` |
| 2 | invalid arguments (clap) | invalid arguments | any refusal before connecting (bad arguments, unknown targets, project or variant, unreadable inventory) | invalid arguments | invalid arguments |
| 3 | — | — | nothing not met, but something could not be checked | — | — |
| 1–254, 255 | — | — | — | — | one site: WP-CLI's own status (its 255 arrives as 254); 255 = apvm could not run it, or did not see it end (it may have run in part) |

A reader of stdout that goes away (`apvm wp list … | head -1`) does not change
these statuses.

## All error codes

Stable `snake_case` codes, shown as `✗ <code>: <message>` and in `--json`
(`"code"`), and in the Node bindings' reports (their rejections use
PascalCase `err.code`s instead, e.g. `InvalidArg`). Each command's section says
which it returns and the remedy apvm prints.

| Area | Codes |
|------|-------|
| SSH | `ssh_missing` (no usable OpenSSH client), `ssh_auth_failed`, `ssh_host_key_unknown`, `ssh_host_key_changed`, `ssh_unreachable`, `ssh_timeout`, `ssh_connection_lost` (dropped after the script started: it may have run in part), `ssh_failed` (any other ssh failure, an invalid host certificate, a login shell that did not run apvm's script) |
| sudo, identity | `sudo_missing`, `sudo_password_required`, `sudo_not_allowed`, `sudo_requiretty` ([sudoers recipes](#sudoers-recipes)); `owner_is_root`; `plugins_dir_mismatch` (WordPress uses another plugins directory, a link the site could plant, or an `--owner` that does not own it); `probe_failed` (a probe step printed what apvm cannot read with certainty) |
| WordPress | `wp_cli_missing`, `not_wordpress`, `wp_not_installed`, `wp_user_missing`, `wp_user_invalid` ([WordPress user](#the-wordpress-user)); `plugins_dir_not_writable` (a probe warning) |
| Plan (item `blocked`) | `not_installed`, `already_installed` (`--if-installed fail`), `unmanaged_plugin` (a must-use plugin or drop-in), `undetermined` (the site cannot tell which plugin or which status), `variant_conflict` (two variants of one slug; siblings activated together without `--keep-siblings`), `dependency_cycle`, `requirements_unmet` (`Requires PHP` / `Requires at least` above the site's), `file_mods_disallowed` (`DISALLOW_FILE_MODS`; `--allow-file-mods`) |
| Apply | `verification_failed` (a step ran, the re-read does not show its result), `state_drifted` (the site changed since the plan: nothing done for that step), `outcome_unknown` (the connection was lost during a change and the state could not be read back), `health_check_failed` (WordPress does not boot after an activation: run the printed `recover:` command), `wp_command_failed`, `timeout`, `site_locked`, `ownership_unfixable` |
| Upload | `package_invalid` (a zip breaks an inspection rule, or changed since it was inspected), `insufficient_space`, `upload_corrupted`, `staging_failed` |
| Build (`wp install <PLUGIN> <GIT_REF>`) | `build_failed` (git, GitHub, the build's commands, the cache); `build_timed_out` (stopped at a time limit: `--build-step-timeout`, default 30 min, or `--build-timeout`, default 1 h in all; no site changed); `not_approved` (code not approved: a fork PR, an untrusted `--repo` clone, another owner's `--from-repo` repository); `container_unavailable`, `container_failed` ([in a container](json.md#failures-and-refusals)); a missing git reference, unreadable config, or a `--from-repo` repository not found is `invalid_input` |
| Status queries | `expectation_not_met`, `undetermined` |
| Input, inventory | `invalid_input`, `confirmation_required` (no terminal and no `-y`), `inventory_invalid`, `inventory_unsupported` (written by a newer apvm, unreadable), `inventory_read_only` (newer, readable), `inventory_io`, `inventory_locked`, `inventory_changed` |
| Other | `process_failed` (a local program, such as `ssh`, could not be started or read), `internal_error` (should not happen; replaces a crash) |

