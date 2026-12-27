# The GitHub token in a container build

Status: **planned, follow-up** of [container-builds](container-builds.md) ("CB"), after it is released. Not started. CB needs no change for it (§5). Facts of 2026-12-27; verify them again before starting. Paths are under `crates/`. Independent of [container-php-choice](container-php-choice.md) and [container-firewall](container-firewall.md).

## TL;DR

- **`apvm build wp-rocket pr:12 --container --expose-token`** gives the build's commands your GitHub token. Node.js: `exposeToken: true`. The default stays: no token inside.
- **No plugin apvm knows needs it today.** It is for a branch that adds a private Composer or npm package, and for GitHub's request limit.
- **All token forms work:** wherever apvm found it, whatever its kind; for git (`https://`, `git@`), Composer, npm and scripts that read `GITHUB_TOKEN` or `GH_TOKEN`.
- **Always a warning, never a config default.** Every npm and Composer package of the build can take the token: nothing can prevent that once it is inside.
- **Code of others does not get it:** refused, also with `--trust-fork` and `-y`. Recommended; the user decides (§9).
- It goes in through the stdin of each command, so it is in no argument, `inspect`, engine log, image or file. A zip that holds it is refused.
- `APVM_CONTAINER_TOKEN` gives the build another token, with fewer rights, than the one apvm works with.

## 1. Facts

"Lab" = script `~/lab/token/tok.sh` on `apvm-docker-lab` (CB §8), with a made-up token: Docker 29 rootless and rootful, Podman 5.4 rootless.

| # | Fact | How checked |
|---|---|---|
| K1 | WP Rocket and Imagify name no private package and no git address in `composer.json` and `package.json`. BackWPup's three private libraries are fetched by the host (CB §3.11) | their `develop` branches; CB |
| K2 | Composer loads packages from `api.github.com/…/zipball/…`, whose answers carry the limit for requests without a token: 60 per hour and address; with one 5 000 | packagist's metadata, response headers; GitHub's docs |
| K3 | apvm takes the first of: config, `GITHUB_TOKEN`, `GH_TOKEN`, `gh auth token`, gh's `hosts.yml`. The config wins over the variables | `resolve_github_token`, `core/src/git/token.rs` |
| K4 | **Installation tokens, Actions' own included, look different since 2026:** `ghs_<app>_<JWT>`, about 520 characters, with `.` and `-`. Composer 2.11.4 accepts them. **apvm skips one that comes from `gh`:** `has_token_alphabet` allows only letters, digits and `_` | GitHub changelog 2026-10-02; `GITHUB_TOKEN_REGEX` in Composer's `Util/GitHub.php`; `token.rs` |
| K5 | **GitHub's npm registry takes classic tokens (`read:packages`) and Actions' own,** no fine-grained ones | GitHub's docs, "Working with the npm registry", "Managing your personal access tokens" |
| K6 | A fine-grained token is for one owner, chosen repositories and rights, 1 to 366 days or without end (30 days if nothing is said), and always reads public repositories. Actions' own is for the workflow's repository and ends with the job | GitHub's docs |
| K7 | Git asks a credential helper only after a 401: a public repository is read without the token, a private one with it. Set through `GIT_CONFIG_COUNT`, with `insteadOf` for `git@github.com:` and `ssh://git@github.com/`, all three address forms work, and nothing of the token is in `.git/config`. A longer `insteadOf` in `~/.gitconfig` (CB §3.11) still wins | git 2.53, local server |
| K8 | Composer keeps `GIT_CONFIG_COUNT` and adds its own entry; npm passes its environment on to git. Composer writes the token into a git address only after the plain one failed | `Git::cleanEnv`, `Git::runCommand`; `@npmcli/git` 8.0.0 |
| K9 | npm replaces `${GITHUB_TOKEN}` in `~/.npmrc` when it runs: the file needs no secret | npm 12.2.3, local server |
| K10 | **Given on the stdin of `exec -i` it is seen in none of:** `inspect` of container and exec, `events`, `top`, `ps` on the host, the engine's folder afterwards | lab, all three engines |
| K11 | Inside, every process of user 1000 can read it from `/proc/<pid>/environ`; process 1 (root without capabilities) cannot | lab, all three |
| K12 | **On rootful Docker the user with id 1000 of the host can read it too,** as the container's user 1000 is the same one. Not with rootless engines | lab |
| K13 | Rejected way `exec -e NAME`: Podman writes the value into `db.sql` and a file below `overlay-containers`. Docker's debug log prints the request and hides only fields with names such as `secret`, not `Env` | lab; moby 29.1.3, `middleware/debug.go` |
| K14 | Worms in npm packages (Shai-Hulud, 2025 and later) collect exactly these tokens and use them to spread | GitHub blog 2025-12, Datadog |
| K15 | apvm hides a token in the output of a failed command as it is, in base64 at any offset, and cut at the start | `redact_credentials_in_tail`, `core/src/git/auth.rs` |
| K16 | **A crashed process's environment can land in the host's journal:** `systemd-coredump` stores it (`COREDUMP_ENVIRON`). A core limit of 0 does not stop a dump into a program, 1 does | read in the source: Linux 6.12 `fs/coredump.c`, systemd 257 `coredump.c`; not reproduced |

## 2. What the user gets

```text
apvm build <PLUGIN> <GIT_REF> … --container --expose-token
apvm wp install <PLUGIN> <GIT_REF> … --container --expose-token
APVM_CONTAINER_TOKEN=<token>      # the token --expose-token gives, instead of apvm's own; alone it does nothing
```

Node.js: `exposeToken?: boolean | string` in the options of the methods that take `container` (CB §2.3); a string is another token than the instance's. Not in `Apvm.create`. `APVM_CONTAINER_TOKEN` is read by the CLI only.

| Case | What happens |
|---|---|
| No container build (no `--container` and not configured, `--no-container`, apvm inside a container) | refused: X1, before anything runs |
| No token found | refused: X2, before the network is used |
| Code of others (fork PR, untrusted `--repo` or `--from-repo`) | refused: X3, as soon as it is known, instead of the question. Trusted `--repo` and `--from-repo` (the plugin's owner) get it |
| Docker on another machine (address `tcp://` or `ssh://`) | W3 after W1 |
| Served from the cache, or a release download | nothing is built, nothing gets the token: no warning |
| `--warm-cache` | as a build: warned, stored |
| `-y` of `wp install` | changes nothing: the warning appears |

Texts (`<source>` as `TokenSource` prints it, or `APVM_CONTAINER_TOKEN`):

| # | When | Text |
|---|---|---|
| W1 | Before the first command (notice `token_exposed`; Node.js: a `BuildEvent::Warning`) | `This build's scripts get your GitHub token (<source>): wp-rocket's own and those of every npm and Composer package it installs. Any of them can use it or send it away, with all the rights it has.` |
| W2 | CLI, after W1, if the token is no `github_pat_` or `ghs_` | `Safer: put a token into APVM_CONTAINER_TOKEN that can only read what the build needs and expires soon.` |
| W3 | After W1, see above | `The token goes to docker at <address>: who runs that machine can read it, and without TLS so can the network between.` |
| X1 | reason `noContainer` | `the GitHub token can only be given to a container build`; CLI adds `: add --container, or leave out --expose-token`, inside a container only `: leave out --expose-token` |
| X2 | `noToken` | `there is no GitHub token to give to the build` |
| X3 | `untrusted` | `code of others never gets your GitHub token: build it without. If it needs a private package, review it and push it to a branch of <owner/repo> first`, the plugin's own repository: a fork of the user's is code of others too (`is_trusted_owner`) |
| X4 | A zip holds the token | `the zip holds your GitHub token (in <entry>): it was neither delivered nor cached. A build script wrote it there` |

- X1 to X3: `Error::TokenRefused { reason }`, JSON code `token_refused`, `err.code` `TokenRefused`. X4: `Error::Build`. An unusable `APVM_CONTAINER_TOKEN` (spaces only, line break): the error of `unusable_token`, naming it, never the value.
- Summary: `Container: PHP 7.4 (docker), with your GitHub token`. JSON: `build.container.token`: `true`, from the cache `null`. `wp install`: the plan's `Source` line ends with `; in a container, with your GitHub token`, W1 stands in the plan, so its question covers it, starting with `If it is built, its scripts get …`, as the cache is asked later; run log ` expose-token yes`.
- **Help:** `Give the GitHub token to the build commands in the container (default: they never get it). Every npm/composer script of the build can then use it or send it away. Only for private packages the build needs; never for code of others.`
- **No error or hint proposes the option,** also not when Composer reports a missing login: people and agents would add it without thinking. Only the docs name it.

**Docs (CLI and npm README):** when it is needed (K1, K2) and that it usually is not; W1; which token to make: fine-grained, one owner, only the repositories needed, `Contents: read`, 1 to 7 days; for GitHub's npm registry a classic one with only `read:packages` (K5); in Actions the job's own with `permissions: contents: read`. After a doubt: revoke it on GitHub. What §4 does not protect. **Skill:** `Never add --expose-token on your own, also not to repair a failed build: only when the user asks for exactly that; name the risk first. Never ask for a token's value or print it.`

## 3. Design

- **Which token:** `ContainerRequest.token: Option<GivenToken>` with `Own` or `Other { token, origin }`; `Debug` masks it. The CLI fills `Other` from `APVM_CONTAINER_TOKEN`, Node.js from the string; core reads no new variable. Checked with `token_problem`. The host's work (clone, private libraries) keeps apvm's own token.
- **What a command gets,** made on the host by a pure function `token_env(token) -> Vec<(name, value)>`:

| For | Value |
|---|---|
| git | `GIT_CONFIG_COUNT=4`: `credential.helper` empty; `credential.https://github.com.helper` = `!f() { [ "$1" = get ] && printf "username=x-access-token\npassword=%s\n" "$GITHUB_TOKEN"; }; f`; `url.https://github.com/.insteadOf` twice (`git@github.com:`, `ssh://git@github.com/`). `GIT_TERMINAL_PROMPT=0` |
| Composer | `COMPOSER_AUTH={"github-oauth":{"github.com":"<token>"}}`, made with `serde_json` |
| gh, curl, scripts | `GH_TOKEN`, then `GITHUB_TOKEN` |
| npm | a file `/work/home/.npmrc` in `pack`'s `extra` (CB §3.5) without a secret: `//npm.pkg.github.com/:_authToken=${GITHUB_TOKEN}` (K9). The project's own `.npmrc` names the scope, as it must anyway |

- **How it gets in:** the step's `exec` gets `-i`; its text starts, before the command, with (tested with dash, bash and BusyBox):
  `umask 022; while IFS= read -r l; do [ -n "$l" ] || break; export "$l"; done; [ -n "${GITHUB_TOKEN-}" ] || exit 97; exec </dev/null; `
  apvm writes the lines `NAME=value`, `GITHUB_TOKEN` as the last one, then an empty line, and closes stdin. Values are never read as shell text. A cut transfer has no `GITHUB_TOKEN`: exit 97, reported as `the build's variables did not arrive`, and nothing ran. New in `apvm-process`: `output_tail_fed(command, input: &[u8], most)`, as `output_tail` gives no stdin and `feed` wants a file, which must not hold a token.
- **How long:** in the environment of each command and what it starts; in no file of apvm's. A process left in the background keeps it until the container ends, right after the zips are out.
- **Another machine:** only told (W3), as the user chose that engine and it gets the sources anyway. Podman gets no W3: on macOS and Windows it always counts as remote, over SSH to its own virtual machine.
- **Crashes (K16):** a container that gets a token is started with `--ulimit core=1:1`.
- **Output:** the container's runner hides the given token as apvm's own (K15), also if they differ. `APVM_CONTAINER_TOKEN` joins `CREDENTIAL_ENV_VARS`, and system builds never get it, trusted ones neither.
- **Zip:** after `staging::inspect` (CB §3.5), only for builds that had a token, a scan of every entry's name and unpacked content, within the zip check's limits, for the token as it is and in base64 (`credential`, `inside_base64`). Hit: X4, with the name escaped and hidden.
- **Cache: the key does not change.** A token can change a result (an optional private npm package is skipped without it), but so can `GITHUB_TOKEN` in a system build today. The code is the same trusted commit, the zip is scanned, and a hit saves giving the token at all. `--no-cache` builds anew. Rejected: a mark `+apvm-token` (each user would build and give the token again), never storing (the same).
- **Second lock:** `build_checked_out` refuses a token together with `strip_credentials` (X3), whatever the layers above did.

## 4. Decisions and security

| # | Decision | Reason, alternatives in one line |
|---|---|---|
| D1 | `--expose-token`, a switch that names the danger | `--container-token` looks as if it takes the token: it would land in the shell history. Never a value on the command line |
| D2 | Typed for each command; no config key, no variable that switches it on | A default would give the token to every later build unseen; needed rarely (K1) |
| D3 | **Code of others: refused, not asked** | Its author writes the scripts, so a yes means handing over the token; the approval is about this machine and the site. BackWPup's libraries come without it. The way out (a branch of the plugin's repository) needs a review. **Alternative for the user:** §9 |
| D4 | Trusted code: warning, no question | The user's wish; the typed option is the consent; a question would stop scripts |
| D5 | GitHub's token only; not `NPM_TOKEN`, the user's `COMPOSER_AUTH`, SSH agent | Nobody needs them today. `NPM_TOKEN` often may publish, `COMPOSER_AUTH` holds logins of many services, the agent is all keys and needs a mount (CB D1). `git@github.com:` works without keys |
| D6 | github.com only | apvm knows no other GitHub |
| D7 | `APVM_CONTAINER_TOKEN` | Without it the advice for a small token cannot be followed: apvm's own must read the plugin, and a configured one wins over variables (K3) |
| D8 | stdin of each `exec` | Rejected: `-e` (K13); `run -e` (`inspect`); a file in `/work` (the engine's disk); a mounted file (CB D1); process 1 (another user, cannot pass it on) |
| D9 | Credential helper instead of apvm's own header (`TokenAuth`) | The token goes only where it is needed (K7), and an expired one does not break public repositories |

**Protects:** against leaks by accident: process lists, engine data and logs, image, apvm's messages and logs, cache, zip; against code of others.
**Does not protect:** the token from the build itself. Any package of a trusted build can send it away or use it at once; an output or a zip can hold it in a form that is not looked for (hex, reversed, in lines, a nested archive). Who may use the engine, root, and on rootful Docker the host's user 1000 (K12) can read it while the build runs. Only few rights and a short life limit the damage.

## 5. What CB must prepare: nothing

`ContainerRequest`, `Error`, events and `build.container` can grow; `Held::exec` takes options, `pack` an `extra`; the runner already hides tokens. CB's sentences "cannot read your … token" about code of others stay true with D3. To change here: the README's and the skill's "What it protects" (add `unless you give it with --expose-token`).

## 6. Risks

| Risk | Mitigation |
|---|---|
| A stolen token | D2, D3, W1, W2, short-lived token; docs: revoke |
| Agents or scripts add the option to repair a build | No hint names it; the skill forbids it |
| A path for untrusted code is forgotten | Checked twice (§3); a test per source of code |
| A later kind of token has other characters | Values are data everywhere; one table test over all kinds |
| Existing builds change | No token: same arguments, no `-i`, no `.npmrc`, no scan; existing tests unedited |

## 7. Phases

Stack: as CB; no new dependency. Every phase: CB §6's rules (validation, docs and samples in the same change, fake engine; real engines in CI or the lab only; made-up tokens). At most three workers.

| | What | Effort | Difficulty | Depends |
|---|---|---|---|---|
| P1 | **Tokens from `gh` in the new form (K4):** `has_token_alphabet` in `core/src/git/token.rs` also allows `.` and `-`. Tests: each kind from `gh auth token` and `hosts.yml`; `@`, `/`, `:`, spaces, escapes still refused. Useful without the rest | XS | easy | – |
| P2 | **Way in:** `output_tail_fed` in `process/src/captured.rs`; in `container/src/run.rs` `exec_with(dir, command, &SecretEnv)` (`Debug` masks; names `^[A-Z0-9_]+$`, values without line breaks or NUL). Tests: value with quotes, `$()`, 600 characters; cut transfer; command that never reads; the value in no argument and no error; `--ulimit core=1:1` only with a token; with a real engine K10, K11, and `ulimit -Hc` is 1 in a step | S | medium | CB |
| P3 | **Core:** `core/src/build/container_token.rs` (`token_env`, `.npmrc`), `GivenToken`, refusals X1 to X3, W1, W3, second lock, hiding, `CREDENTIAL_ENV_VARS`; `core/src/commands/{container,build,local_build,checked_out,trust}.rs`, `error.rs`. Tests: all kinds (`ghp_`, `gho_`, `ghu_`, `ghs_` old and new, `github_pat_`, 40 hex digits) × git (three address forms, local server), Composer, npm; each source; X3 for fork, `--repo`, `--from-repo` with each approval; W3 per address, none for Podman; a hit gives nothing and warns not; stored under CB's key | M | hard | P2 |
| P4 | **Zip scan:** `core/src/build/token_scan.rs`, X4. Tests: in content, name, base64 at three offsets, across two read blocks, deflated and stored; no hit; limits; nothing delivered or cached | S | medium | P2 |
| P5 | **CLI:** `cli/src/commands/build{.rs,/container.rs,/advice.rs}`, `wp/install{.rs,/build.rs,/json.rs}`, texts, `APVM_CONTAINER_TOKEN`, JSON samples, README, skill, AGENTS.md lists. Tests: refused with `--zip` and `--no-container`; W2 per kind; no error or hint names the option; the value in no output, log or JSON | M | medium | P3, P4 |
| P6 | **Node.js:** `napi/src/{apvm,types,error,sites_install_build}.rs`, README, `__tests__/container.test.ts`: `true`, string, `false`, no container, untrusted, warning event | S | easy | P3, P4 |
| P7 | **CI and release:** with the job's own token (`contents: read`), WP Rocket from a local clone (as CB P6.1b) with one more npm script: `git ls-remote` of this repository in the three address forms, `curl` of `api.github.com/rate_limit` with `GH_TOKEN`, `composer diagnose`; the last two show more than 60 requests only with a token that arrived; K10 on both engines; release | S | medium | P5, P6 |

P1 ∥ all; P3 ∥ P4 (`core/src/build/mod.rs`: P3 owns, P4 adds its line); P5 ∥ P6. P3 and P4 are released together or not at all.

## 8. Not verified

- A real token against github.com (none was used): git, Composer and npm with a private package; `gho_` and `ghu_` tokens at GitHub's npm registry. P7 covers Actions' own; a private package needs one try by the user.
- Whether each zipball request counts against the 60 per hour (K2); no build of CB's lab hit that limit.
- K16, and that `exec` takes over the container's core limit on every engine (P2 checks).
- Docker's debug log was read in the source, not produced. Docker Desktop, Windows, remote engines: as CB §9.
- An organization with SAML may want a classic token to be authorized for it first.

## 9. For the user

**To decide: may code of others get the token?** You asked for "allow and warn".
- **Recommended, as planned: refused** (D3).
- Alternative: allowed after the approval of that code, with W1 in the question; with `--trust-fork` W1 only. Then X3 and the second lock go, and CB's texts T4, T6 and T12 (`cannot read your files, keys or token`) need a form without `or token`. About S more, in P3 and P5.

**To know:** "all token forms" is read as every GitHub token; npm, Composer and SSH logins stay outside (D5).
