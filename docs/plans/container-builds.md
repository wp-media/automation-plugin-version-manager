# Building in a container (Docker, Podman, OrbStack, …)

Status: **planned** for **3.10.0**; third version, after the second audit; P1, P2, P3, P4, P5, P6.1a, P6.1b, P7.1 and P7.2 are done, only the release (P8.1) is left. Paths are under `crates/` unless they start with `docs/`, `tests/`, `.github/`, `.claude/` or `__tests__/`. Measured on 2026-12-27 in a lab (§8); develop at `57612a2` (3.9.0 released). Follow-up plans: [container-php-choice](container-php-choice.md), [container-firewall](container-firewall.md), [container-token](container-token.md).

## TL;DR

- **`apvm build wp-rocket pr:12 --container`** runs the plugin's build commands in a throwaway container. `apvm config set container true` makes it the default; `--no-container` builds on the system once. `wp install` of a build and Node.js can do the same.
- **Each plugin is built with its own lowest PHP**, read from its `Requires PHP` header at the commit that is built.
- **Only the build commands run in there.** GitHub, git, the token, licenses, the trust question, the cache and the delivery stay on the host. Nothing of the host is mounted: sources go in and zips come out through the engine's own pipes.
- **What a malicious npm/composer script can do:** it cannot read your files, keys or token. It can reach the internet, your local network and services on this machine: a firewall is the follow-up plan. The question about untrusted code stays.
- **One small image, made on first use** from text inside apvm, in about 15 s. Before that apvm tells the cost: about 90 MB to download, 370 MB of disk while it is made, 210 MB kept. No compose, no volumes, no build cache left behind.
- **A cached build never touches the engine.** Container builds have their own mark in the cache key; nothing else of the cache changes.
- **apvm recommends the container** where it helps: before it builds code of others, and when the system's PHP is not the plugin's lowest one (a warning, never a stop).
- **The container dies with apvm** (Ctrl-C, `kill -9`, `process.exit()`, time limits). After Ctrl-C or a kill the build's temporary folder stays on the host, as without a container.
- **BackWPup** needs three private libraries: the host fetches them with your token and copies them in. The token never goes in (P7.1, P7.2).

## 1. Facts behind the decisions

"Lab" = the machine of §8. Each row was run, unless a source is named. Gaps in the numbers of facts, errors and decisions are points that are gone (F26–F29: the firewall plan).

| # | Fact | How checked |
|---|---|---|
| F1 | **The PHP version changes the zip.** WP Rocket has no `composer.lock`. Built with 8.4 it ships `symfony/css-selector` 7.4 and refuses to run below PHP 8.2 (`platform_check.php`); with 7.4 it ships 5.4 and runs from 7.4 on. The plugin's header says 7.4 in both | lab, develop `540f247` |
| F2 | **Same PHP version, same result as on the host.** WP Rocket, 8.3.38 on both sides: every file identical. Imagify: identical but for the autoloader's class name (F4 edits `composer.json`) | `diff -r` of the unpacked zips, first version's image; again in P3.3 with today's, PHP 8.4 |
| F3 | Today all three plugins happen to declare the same lowest PHP: `Requires PHP: 7.4`. Each header may change on its own | their repositories; BackWPup: the published plugin |
| F4 | **Imagify cannot be built with its own lowest PHP as it is:** `require-dev` has `roave/security-advisories: dev-master`, which conflicts with every PHP that is not the newest patch; `--no-dev` does not help. After `composer remove --dev --no-update roave/security-advisories` it builds with 7.4, 8.0, 8.3, 8.5. `composer.json` is not in the zip | lab |
| F5 | That package only blocks versions with known holes. Composer 2.11 does so itself (`policy.advisories.block`, default `true`) | getcomposer.org/doc/06-config.md |
| F6 | **BackWPup needs the packages `inpsyde/backwpup-archiver` (0.6.1), `inpsyde/backwpup-restore-shared` (0.20.13), `inpsyde/backwpup-shared` (dev-master)** from the private repositories `wp-media/backwpup-{archiver,restore-shared,shared}`: tags and a branch name. Its own repository forbids GitHub forks and has none, so untrusted BackWPup code comes only with `--repo` or `--from-repo` | `installed.json` of the published plugin; GitHub (`allow_forking: false`, read by the supervisor) |
| F7 | Private packages build without credentials from a bare repository inside the container: git `url.<file>.insteadOf` plus Composer's `preferred-install: source` for `inpsyde/backwpup-*`; by branch, range, exact tag, and with a lock file. **With the default branch and tags only**, `dev-master` and tags work; another branch gives Composer's `could not be resolved`. With `--prefer-dist` it fails. Without history (`--depth=1`) it fails too: Composer clones with `--reference`, which refuses a shallow repository | lab, stand-in library, `priv2.sh`, `priv3.sh` |
| F8 | Image contents: Alpine 3.23, Node 24.24, npm, git, bash, curl, rsync, zip, unzip, Composer 2.11.4; PHP on top. All of 7.4 and 8.0–8.5 can be made | lab |
| F9 | Rejected bases: `php:7.4-cli` 626 MB, `node:24-alpine` 238 MB, `composer:2` 311 MB; Node copied from `node:24-alpine` instead of `apk`: 293 MB | lab, `docker images` |
| F11 | Build times, container (nothing cached) against host (warm caches): WP Rocket 14–16 s / 15 s; Imagify 23–45 s / 20 s, once 64 s. Starting, copying in and out, removing: 1–2 s | lab |
| F12 | Imagify's peak: 1.6 GB memory, 866 MB in the work folder, 54 processes | lab, cgroup |
| F13 | **The container ends with its client:** 70–320 ms after `kill -9` of the client; also when stdin closes, at the deadline, at Ctrl-C. No container and no volume left, while a script ignored signals. Docker rootful and rootless, Podman rootless | lab |
| F14 | **A container reaches much of the host's network:** the host's `0.0.0.0` ports, other containers, the LAN, on OrbStack even `127.0.0.1` services through `host.docker.internal`. **Colima too:** Lima's `host.lima.internal`, to which Colima points `host.docker.internal`, "includes services that listen only on the host's `127.0.0.1`". **A Podman machine most likely:** gvproxy turns its host address into `127.0.0.1` by default (on WSL gvproxy is used with `--user-mode-networking` only). **Docker Desktop most likely:** its documentation only says "the internal IP address of your host", and that a process on the host makes the connections | lab; Lima's documentation (network/user), Colima's `yaml.go`, gvproxy's `config.go`, Docker's and Podman's documentation, read 2026-12-28, none of them run |
| F15 | A step (user 1000) has no capability, `NoNewPrivs`, seccomp, no lasting write outside `/work` and `/tmp`; it can neither signal process 1 nor read its environment or open its stdin, because process 1 is root without capabilities. As the same user it could. **Podman's seccomp profile lets it make a user namespace, with all 41 capabilities in there** (Docker's does not): a filter of apvm's on top, loaded by `setpriv` (§3.4), takes that away | lab, both engines |
| F16 | `/run/systemd/container` is `lxc` on an OrbStack machine, and its root's mount source has `/containers/` in it: neither may count as "in a container". `/.dockerenv` (Docker), `/run/.containerenv` (Podman) are right; BuildKit's `RUN` has neither, but `/etc/hosts` mounted from `…/executor/`. A WSL distribution imported from a container's export has `/.dockerenv` | lab |
| F19 | `--rm` also removes anonymous volumes. **`podman rm -f` does not: it needs `-v`** | docs; lab |
| F20 | Without `umask 022` files made in a step were `0666`/`0777` on rootless Docker, which `zip` records | lab |
| F21 | The CLI and the npm package share `~/.apvm/cache` in different versions; the store refuses a newer schema | `storage/src/db/mod.rs` |
| F22 | The store's version charset has `+`; its limit is 64 characters. A version it refuses is a lookup miss and a "not cached" warning, never an error | `validate_version` in `storage/src/paths.rs`; `fast_path_lookup_and_copy`, `answer` in `turn.rs` |
| F23 | `config.json`: an older apvm ignores an unknown key, and drops it at its next `config set` | `RawConfigFile` in `config/src/config.rs` |
| F24 | `apvm_process::output` keeps all a command prints in memory | `process/src/lib.rs` |
| F30 | **Images made with `run` + `exec` + `commit` leave no build cache.** With `docker build` (BuildKit) 854 MB stayed after the images were removed (audit) | lab |
| F31 | **Disk, `du` of the engine's data folder, rootless Docker 29** (containerd store: keeps each layer compressed and unpacked), MiB: empty 10; base + PHP 7.4 200; after one and after ten builds 200; another apvm's image beside it 376, old one removed 200; after `container clean` 10. Podman (no compressed copy): 138 | lab; `disk.sh` and `upd.sh` with the 3 MiB larger image of the second version |
| F32 | **Cost of making as apvm does it**, MB (10⁶), download / peak / kept. arm64: base + PHP 7.4 87 / 323 / 197; alone PHP 8.0 35 / 171 / 34, 8.1 40 / 202 / 45, 8.2 42 / 207 / 47, 8.3 43 / 214 / 48, 8.4 46 / 233 / 52, 8.5 49 / 261 / 57. amd64 (by emulation): 88 / 339 / 200; 36 / 183 / 36, 40 / 213 / 47, 42 / 218 / 49, 42 / 230 / 51, 47 / 240 / 52, 50 / 287 / 62. The peak has PHP's tar in it (24–48 MB, a file of the host). The base alone never had more than 170. Rootless and rootful Docker 29 within 1 MB of each other; Podman 83 / 239 / 134, then 35–49 / 140–216 / 26–43; Docker with the older store (`overlay2`) 87 / 249 / 144, then as Podman. After the images are removed: as before, on all three. First image 8–10 s, each further one 2–4 s with the downloads from a local mirror | lab, `du -x` every 30 ms and bytes received |
| F33 | Two processes that make the same image at once both succeed; the loser's image stays without a name until it is removed | lab |
| F34 | Removing `alpine@sha256:…` in Docker also removes a tag `alpine:3.23` of the same image. `.RepoTags` of an image pulled by digest is `["…/alpine@sha256:…"]` on Docker 29 and `[]` on Podman. The rule of §3.3 kept the user's tagged image and removed the rest | lab, `race.sh`, both engines |
| F35 | `docker commit` and `podman commit` write the container's environment into the image: a proxy with its password, from `~/.docker/config.json` or `http_proxy`. `--change 'ENV http_proxy= …'` removes it from what the engine shows, but Docker's older store (`overlay2`) keeps it in `container_config`, which `docker save` writes out. Started with `--env http_proxy=` (every name, both cases) the container never has it; at `run` of the image the engine sets it again | lab |
| F36 | **Podman's `containers.conf` joins or gives away much by default,** and each has an option against it, in `isolation()` of `container/src/run.rs`: `env_host`, `env`, `netns`, `pidns`, `ipcns`, `utsns`, `cgroupns`, `cgroups="disabled"` (no limit holds), `privileged` (all capabilities in spite of `--cap-drop ALL`). **`podman exec` reads `privileged` there too,** whatever the container has: a full bounding set, until the `exec` gets `--privileged=false` itself. Podman also copies this machine's `/etc/hosts` (`--no-hosts`), and `mounts.conf` puts copies of files at any path, as a rule `/run/secrets` (an empty mount there hides them). **Where Podman has empty mounts of its own** (`/dev/shm`, `/dev/mqueue`, `/run`, `/var/tmp`) a folder of this machine that is in memory too, such as its `/dev/shm`, cannot be told from them, and `podman inspect` misses `volumes`. So `isolation()` mounts these itself: then Podman ignores `volumes` for that place, and does not start with `mounts` (E6, `duplicate mount destination`). **`volumes`, `mounts`, `devices` and `mounts.conf`: no option that every Podman has** (`--default-mounts-file` is unknown to Podman on macOS and Windows). `/proc/self/mountinfo` and `/dev` in the container show all of them; `podman inspect` misses those of `mounts.conf`. `userns`, `init`, `umask`, `pids_limit`, `read_only`, `default_capabilities` do no harm. `--unsetenv-all` needs Podman 4.0; a proxy from apvm's environment stays with it | lab, Podman 5.4, the four places also with a remote one and 4.3.1 (there only `/dev/shm` and `/dev/mqueue` could be had); `run_e2e.rs`; Podman's release notes |
| F37 | `docker ps` takes 9 ms, `podman ps` 20 ms; an engine that accepts and never answers is ended by a 1 s limit | lab |
| F38 | A step over the memory limit exits 137 and the container lives on. `fallocate` of 5 GiB was seen by the disk watch only after 11 s on btrfs, whose free-space number lags | lab |
| F39 | A local `gulp` (every project with a gulpfile has one, as `gulp-cli` needs it) brings the command: `npx --no-install gulp free …` works without `gulp-cli` | lab, stand-in project |
| F40 | `composer --version` prints `PHP version 8.3.38 (/usr/bin/php8.3)` on **stderr**, the PHP Composer itself runs with, since Composer 2.7 (#11866). A `composer` whose first line names a fixed PHP uses another one than `php` on `PATH` | this machine; Composer's changelog |
| F41 | All of a build that is not served from the cache goes through `build_checked_out`: registry, `--repo`, `--from-repo`, warm, licensed, `wp install`. It is called only when variants are left after the last cache lookup, and after the approval of untrusted code | `run_clone_build` in `commands/build.rs`, `build_variants` in `commands/local_build.rs` |
| F42 | **`docker` can be Podman** (package `podman-docker`): `docker --version` then prints `podman version 5.4.2` on stdout; Docker prints `Docker version 29.…`. Taken for Docker, it would miss Podman's options (F36) | lab, a copy of the package's wrapper |
| F43 | An image removed by another apvm between `pull` and `run` gives `No such image` / `image not known`; pulling and starting once more succeeds. An image in use cannot be removed: the remove fails | lab, `race.sh` with a pause, both engines |
| F44 | Removing base and PHP image in one command by id left an untagged base (186 MB) on Docker 29 | lab |
| F45 | Docker Hub limits downloads per network: `429 Too Many Requests` was hit in the lab. `public.ecr.aws/docker/library` serves the same digests (seen for Alpine and all PHP versions but 8.4, whose check was refused for its rate) | lab |
| F46 | **`config.platform.php` in a `composer.json` is the PHP Composer picks libraries for, whatever runs it.** BackWPup pins `7.4`: its zip does not depend on the system's PHP that way (published plugin: platform check 70400). WP Rocket and Imagify pin none. Composer takes `7` as 7.0 and a number (`7.4` without quotes) as absent | the audit of P1.3, reproduced; Composer 2.11.3 (`show --platform`); their public `composer.json` |
| F47 | With `DOCKER_HOST` set, Docker's context is `default`, whatever machine that is; `docker context inspect` with `{{.Name}} {{.Endpoints.docker.Host}}` tells the address too, without the engine | lab |
| F48 | **An engine's `run` stopped between its `create` and its `start` leaves its container for good.** Killed: 5 of 40 starts on Docker, 13 of 40 on Podman, of status `created` (Podman also `initialized` and `Storage`, seen with `ps --external`), with volumes, on Podman also volumes alone. Interrupted by Ctrl-C: one ran on. **Docker under load can also miss an end of stdin that comes before the start:** one container of some 240, with 40 starts at once, ran on, and killing its client did not help. As apvm does it now (§3.4): the CLI and an apvm that goes on left none, with 1, 5 and 40 at once; `process.exit()` and Ctrl-C none but that one. 40 at once took up to 68 s to be gone | lab, `container/tests/engine_e2e.rs` and scripts around it |
| F49 | **`docker image prune`, also with a label filter, makes every `docker pull` in progress fail** (`lease does not exist`): 8 of 8 on Docker 29 with the containerd store. Removing images one by one does not | lab |
| F50 | **A download or a commit stopped half-way leaves what no command shows.** Podman: `/var/tmp/container_images_storage*` (up to 43 MB), layers without an image (a commit: 105 MB for good; a download: up to 123 MB until the same image is pulled and removed again), also when it stops itself because nobody reads its progress. Docker with the containerd store: up to 171 MB for 8 hours. As apvm does it (§3.3): none on Podman after 29 stops (`kill -9`, Ctrl-C) | lab |
| F51 | With the containerd store and the system's containerd (rootful Docker 29) the images are in `/var/lib/containerd`, not in `.DockerRootDir`; `.Containerd.Address` tells which containerd it is | lab |
| F52 | When the container ends, an `exec` client in it ends within 0.1 s: status 137, on Podman also 255. Later ones: 1 (Docker), 125 (Podman). A process that a step leaves behind with stdout open holds Docker's client for 2 s, Podman's not at all | lab |
| F53 | Without a terminal the engines' "detach" bytes (Ctrl-P Ctrl-Q) in the stdin of `exec -i` are bytes like others | lab |
| F54 | Podman refuses `--filter status=dead`; `{{.State}}` and `{{.RunningFor}}` of `ps` are worded alike in both | lab |
| F55 | **Removing a container takes long with many files** (200,000: 4 s; more with 300,000), and `run` ends, with its status, only after that. Process 1's last line comes at once | lab, the audit of P2.3 |
| F56 | **A dockerd that is started anew in the middle of a build forgets the container's volume:** the container goes, the volume stays, dangling. With `live-restore` the container itself lives on after `run` ended with 125. Podman has no such service and refuses `volume-label` | lab, `run_e2e.rs` with `APVM_E2E_RESTART` |
| F57 | Docker with `default-cgroupns-mode: host` shows a container the path of its control group. `--cgroupns` needs Docker 20.10 (API 1.41) | lab; docker/cli's `opts.go` |
| F58 | `image inspect --format`: Podman knows `.ID`, not `.Id`; Docker both. Docker's `ps --filter ancestor=` also gives the containers of images on it, Podman's does not. **Docker with the containerd store keeps an image that was removed, without a name, while another one stands on it** (Alpine below apvm's base; apvm's below a user's image): `dangling=true` does not list it, only `-a` does; it takes no space of its own and goes with the last image on it | lab, `upkeep_e2e.rs` |
| F59 | Podman's `info` tells with `.Host.ServiceIsRemote` that it works with another machine, but `.Host.RemoteSocket.Path` is that machine's own name for its socket, which looks like one of this machine. How it is reached is in `podman system connection list` (`{{.Default}} {{.URI}}`, with user and password). Which of `CONTAINER_CONNECTION`, `CONTAINER_HOST` and the default counts: F70; the list does not show it | lab, Podman 5.4 |
| F60 | **`docker commit` of a running container copies the container's labels into the image,** and each container of that image has them: a user's copy of a build container carries `dev.apvm.container=1` under any name | the audit of P2.4, lab |
| F61 | **OrbStack's limit for a machine (the lab: 15 GiB, `orb config get machine.apvm-docker-lab.disk_bytes`) ends in `No space left on device` with most of it free.** It is a btrfs quota (`max_referenced`), and against it count not only the data (3 to 4 GiB) but also what btrfs reserves for each file made, renamed or removed, until its next commit. Imagify's build with its `node_modules` reserves up to 12.6 GiB for some seconds, and so gets to the limit; `df` shows none of it. At 4.5 GiB a program that made empty files beside the build got the error at 3.3 GiB used, with 22 GiB free in `df`: 4 times in 2 builds. All machines of OrbStack share one more such limit (113 GiB), so do not raise the lab's. **It is that machine's, not apvm's:** on ext4 12 builds of Imagify in a row passed, each took up to 1.34 GB for a moment, and the engine kept what it had before them | lab: `/sys/fs/btrfs/*/qgroups/0_*/{max_referenced,referenced,rsv_meta_pertrans}` read during builds; GitHub's runners (P6.1b), Docker 28 and Podman 4.9 |
| F62 | **Podman before 4.0 lacks options that the isolation needs** (`--unsetenv-all`; the others are there) and ignores `CONTAINER_HOST` and `CONTAINER_CONNECTION` without `--remote`: it works with this machine's engine then. So `find` never uses it (E15); `ubuntu-22.04`, on which CI runs `cargo test`, has 3.4.4. A Podman from 4.0.3 on refuses a remote one before 4.0 itself. No Podman does anything when `CONTAINERS_CONF` names a file that is not there. Docker needs no such rule: `volume-label` came with API 1.25 (2017), `--cgroupns` has a fallback (F57) | Podman's source (`cmd/podman/registry/remote.go`, `cmd/podman/common/create.go`, `version/version.go`); lab, 3.4.4, 4.9.3 and 5.4.2 |
| F63 | **Docker's program can work with a Podman** (`DOCKER_HOST` or a context at `podman system service`, Podman Desktop's "Docker compatibility"): `docker --version`, `context` and `ps` do not show it, and everything in `containers.conf` gets through (F36): a file of a folder in `volumes` was read, and `env` and `pidns="host"` held. Only the server's parts tell, `docker version` with `{{range .Server.Components}}{{.Name}};{{end}}`, 12 ms: Docker `Engine;containerd;runc;docker-init;` (rootless also `rootlesskit;slirp4netns;`), Podman `Podman Engine;Conmon;OCI Runtime (crun);Engine;`, nerdctl `containerd;runc;`. **The last `Engine` is Docker's program itself,** which adds it to a server that names none: so it counts only as the first of several. Docker names several parts since 19.03 (2019); before, and for Windows containers, only `Engine`: not used | lab: rootless and rootful Docker 29.10, Podman 5.4; the sources of moby (18.09, 19.03, 20.10, 28.0), docker/cli (18.06 to 29.1), Podman (2.0 to 5.4) and nerdctl 2.0. Docker Desktop, OrbStack, Colima and Rancher Desktop run moby: not asked themselves |
| F64 | **BackWPup's gulp tasks run Composer themselves,** and for `free` it asks GitHub's API about every branch and tag of the plugin's repositories, also of a public one. Without a token GitHub answers 60 questions an hour from one network: the second `free` build failed. With `use-github-api: false` git is asked, by the address as it is written, so it must end in `.git` for the copies (§3.11). A build of all variants then passed with none of the 60 left. | lab |
| F65 | **Composer takes an archive of its cache by the SHA-1 of its address,** without a question to GitHub. `git archive` and GitHub's own archives of the three libraries have the same files, content and modes | Composer 2.11.4 (`FileDownloader`); compared |
| F66 | **A remote Podman's program lacks `--env-host`** (`unknown flag`): every Podman on macOS and Windows, on Linux `podman-remote`, `CONTAINER_HOST`, `CONTAINER_CONNECTION`, `--remote` and `remote = true` in `containers.conf`. Of all options apvm uses it is the only one that is missing; filters of `image ls` are a trap of their own (F69). It is not needed there: that program ignores `env_host`, and the service adds its own environment only for a request that asks for it. `podman version` tells a `.Server` exactly then (7 ms). **What it told may be over when the container starts,** minutes later. So such a `run` has `--remote` before it, which every remote program accepts (hidden in its help), as does the full one: it keeps the connection's order (F70), and without a service it fails (`Cannot connect to Podman`) instead of working with this machine | sources of 4.0.0 to 5.8.0 (`registry.IsRemote()`, `rootFlags`, `setupRemoteConnection`; the programs for macOS and Windows are the same source, not run); lab: the released programs of 4.4.4, 4.9.3, 5.4.2, 5.8.0 |
| F67 | **Two `containers.conf` count for a remote Podman.** Beside the program: the defaults of its options, `mounts` (paths of the machine the service runs on), not `env`, `volumes`, `devices`, `cgroups`, `pids_limit`. Beside the service: `volumes`, `devices`, `mounts.conf`, and what the request leaves out. With all lines of F36 on either side a step had no right and saw nothing of the service's environment; what no option undoes, `added_mounts` told. **A program of Podman 4 leaves `--privileged=false` out of the request** (`omitempty`), and a service from 4.9.3 on (not 4.0.3) then takes `privileged` from its settings: all capabilities, but also the devices of its machine, so `added_mounts` tells it. What gets in is of the service's machine: a Podman machine has no tokens of the user, but shares their home folder; a server's belongs to its owner | the same sources; lab, 5.4, a program of 4 imitated by a request without `privileged` |
| F68 | **Everything else is alike with a remote engine** but the filters (F69). The container ended with its client 40 to 250 ms after `kill -9` or Ctrl-C, no container or volume stayed; exit statuses (7, 127, 137), 60 of 60 right; 300 MB in and out whole, about 1 s each way; the time limits, the full disk, the leftovers | lab, a service of 5.4.2: `engine_e2e`, `run_e2e` with its own `podman-remote` over SSH and over a socket, `image_e2e` and `upkeep_e2e` over a socket, both plugins built over SSH; the released `podman-remote` 4.9.3 and 5.8.0 over a socket: all four, both plugins built, `apvm container` and `clean`, nothing without a name left; Docker 29 with `DOCKER_HOST=ssh://…`: `engine_e2e`, `run_e2e` |
| F69 | **A remote Podman before 5.0 changes the filters of `image ls`, without an error:** it cuts each at every `=` and keeps only the last one of a key. `label=a=b` asks for the two labels `a` and `b` and finds nothing: every build failed with "the image was removed by somebody else at once" and left a base without a name, and a user's copy of a container (F60) without a name was taken for apvm's and **removed**, once 10 minutes old. So a filter for images has only a label's name, and no key twice; whose an image without a name is, `image inspect` tells (the label's value). The filters of `ps` and `volume ls` arrive whole, also two of a key; `until=600s` and `dangling=true` are harmless | sources of 4.0.0 to 5.8.0 (`pkg/domain/infra/tunnel/images.go`, `cmd/podman/containers/ps.go`, `cmd/podman/parse/filters.go`); lab, 4.4.4, 4.9.3 (wrong), 5.4.2, 5.8.0 (right) |
| F70 | **With both `CONTAINER_HOST` and `CONTAINER_CONNECTION` set, Podman 4.4 takes the first, 4.9 and later the second;** either comes before the default connection. `system connection list` shows the same with and without them. Without any connection the program works with its usual socket on this machine. 4.4 does that too for a connection that does not exist; later ones fail | sources of 4.0.3 to 5.8.0 (`resolveDestination`, `setupRemoteConnection`); lab, 4.4.4, 4.9.3, 5.4.2, 5.8.0 |
| F71 | **What is built `FROM` an image of apvm's has its labels, but a longer history.** `docker commit` and `podman commit` add one step, every line of a Dockerfile one more, also `LABEL`. So apvm's base has 3 (Alpine's 2 and the commit), an image with PHP 4. **An image known only by its digest is `dangling` in Docker's older store,** as it has no tag; `.RepoDigests` has its name. One that lost its name has neither, in each of them | lab, Docker 29 with both stores, Podman 5.4, history by programs of 4.4.4 to 5.8.0 |
| F72 | **Under SELinux no container may open its own `/dev/mqueue`,** so `find /dev` ends with an error on Fedora, RHEL and in a Podman machine (Fedora CoreOS), and every build was refused. Its file system holds queues only, no device and no folder, so nothing is missed. Everything else in `/dev` that cannot be looked into is told by its name, as a device would be | GitHub's Intel Mac, Podman 5.8.11, crun 1.31 |
| F73 | **A rootless Podman may have no limits of memory and processes, and `podman info` does not tell.** In a group of its own without controllers (every rootless Podman machine on WSL 2: `cgroup_manager = "cgroupfs"`) crun refuses the container: ``open `memory.max` for writing: No such file``, ``controller `pids` is not available``. In somebody else's group (no systemd session) it starts it without a word and without limits. `.Host.CgroupControllers` lists `memory pids` in that second case, and `[]` in a fresh group where the limits work. With control groups of version 1 Podman drops the limits with a warning; Docker too, where its kernel has none (`info`: `.MemoryLimit`, `.PidsLimit`) | GitHub's Windows, Podman 5.8.11, crun 1.30; lab, 5.4.2 with crun 1.21 and 1.30 in such groups, a plugin built in each; version 1 and Docker from the sources |
| F74 | **Docker's `exec` can end with 0 while its command still runs.** The program closes its half of the connection when stdin ends, at once without `-i`; a relay that then closes the other half too ends the output, and the exit status that is not there yet counts as 0. So do socat (after 0.5 s, its default), a proxy that ends a connection without traffic (any quiet step), and Windows' own relay from `127.0.0.1` to WSL 2 (`DOCKER_HOST=tcp://127.0.0.1:2375` to a Docker in there): all scripts of the image "succeeded" within a second, an image without `bash` got apvm's name, and each later build failed with ``exec: "bash": executable file not found``. A relay that waits a little lets the short commands through and cuts a step: WP Rocket was "complete" with 1 663 of 1 995 files, and cached. So a status 0 counts for nothing (§3.5). With an idle timeout the container's own `run` is cut too, and the container ends: E9. `podman --remote` 5.4 was not affected | GitHub's Windows, Docker 29.7.2 to 29.1.3, times in the engine's log; source of the program (`hijack.go`, `exec.go`); lab, 29.10.2 behind such a relay: `exec … 'sleep 1; exit 7'` ended after 40 ms with 0, without the relay after 1 s with 7; behind socat `sleep 3; exit 7` after 510 ms with 0. That Windows' relay does it is concluded from the log, not seen |
| F75 | **What a Podman's container has of its own can be told, but for a few odd cases.** Runtimes mount below `/proc` and `/sys`: the same file system once more, a part at its own place (read-only); `/dev/null` over a file; over a folder crun's `.empty-directory` or a tmpfs with `nr_inodes=1` (new), with `size=0k` (crun 1.8 to 1.21) or read-only (runc 1.1). They come on top of `volumes`, as do the usual devices. The container's control groups have the root `/`, this machine's `/../..` (both versions). This machine's `/proc` has another number for the asking process; `devices` can give a disk the name `/dev/zero` (rootful), its numbers tell, and any place outside of `/dev`: no mount tells of it (crun: `mknod` there), so the image and the container's own file systems are searched for devices (3 000 files, no measurable time, none in the image). No terminal: neither `/dev/console` nor `/dev/pts/<n>`. **Not told:** this machine's `/sys` in place of the container's; its `/dev/pts` with `ptmxmode=666` (NixOS, or a machine that is itself a container; usual is `000`) if no terminal is open when the build starts, and one opened later appears; below `/proc` and `/sys` a file or folder named `null` at the top of a file system in memory, such as `/dev/shm/null` | `run/fixtures/podmans.txt`, recorded in virtual machines and on GitHub (Ubuntu, the Podman machines of macOS and Windows): Podman 4.3, 4.9, 5.4, 5.6, 5.8; root and rootless; crun and runc; control groups 1 and 2; SELinux. Each setting tried there or in the lab, but a device outside of `/dev`: the lab lets nobody make one, crun's error names the place; sources of Podman, crun, runc, NixOS (`filesystems.nix`) |
| F76 | **A last word on stderr says nothing about stdout:** Docker's program gives both, in no order. Behind a proxy that closes after `apvm: done` the tar with PHP was too short in 3 of 3 runs, and GNU tar takes a tar that ends between two files for whole, so an image without a library would have been kept for all builds | lab, Docker 29.10.2 |

## 2. What the user gets

### 2.1 CLI

```text
apvm build <PLUGIN> <GIT_REF> [OUTPUT] [--container | --no-container]
apvm wp install <PLUGIN> <GIT_REF> …   [--container | --no-container]
apvm config set container true|false          # default: false
apvm config set container-engine docker|podman # default: whichever answers, Docker first
apvm container [status]                        # engine, images and their sizes, whether it can be used here
apvm container clean [--dry-run]               # remove apvm's images, leftover containers and volumes
```

- Every other option works as today: they act on the host side or are part of the command that runs inside. Making the image is a step (`Making the container image`) and counts for both time limits.
- A cache hit needs no engine: it works with Docker stopped.
- **A release that is downloaded is no build** (decided by the user): with a container asked for or configured it is downloaded as always, for every plugin, inside a container too. No E1, E12 or engine, its usual cache entry, no "in a container" in any text. `release:…` always is one; `5.6.8` or `v5.6.8` only if the project has that release, else it is a build with all that applies to one; `tag:…` always builds.
- Summary, after `Version:`: `  Container: PHP 7.4 (docker)`; from the cache `  Container: yes` (the PHP is not recorded). System builds: unchanged. `--json`: `build.container` = `{"php": "7.4", "engine": "docker"}`, from the cache both `null`; `null` for a system build. Phase: `Preparing the container (docker, PHP 7.4)`, with the engine's context if it is not `default` (`docker, context prod`): a remote engine then gets the sources.
- `wp install`: the plan's `Source` line ends with `; in a container`, the run log's `build:` line with ` container yes`; for a bare version, which may be a release, with `; in a container unless it is a release` and ` container unless-release`. `--json`: `source.container` = `yes`, `unless_release` or `no`. With a config file that cannot be read, and neither option typed: `; not known whether in a container`, ` container unknown`, `unknown`.

**When a container is impossible:**

| | `--container` typed | `container true` configured |
|---|---|---|
| apvm runs inside a container | refused (E1) | builds here, with a note (T9) |
| No engine, not running, no permission | refused (E2–E4) | refused the same way: who asked for isolation must not lose it silently |
| The plugin has no container build (none of apvm's own since P7.2) | refused (E12) | refused (E12) |

### 2.2 All texts for the user

One place for the exact texts; the phases name the row. `<engine>` is `docker` or `podman`. "Untrusted code" is a fork PR, a `--repo` clone or a `--from-repo` repository of others. `-y` of `wp install` changes nothing: the same lines appear. PHP numbers and plugin names are examples. Errors: §2.4.

*tail* = `The scripts then run in a container and cannot read your files, keys or token. They still reach the internet and your network, and the zip still holds this code.`

| # | When | Text |
|---|---|---|
| T1 | System build, Composer's PHP is newer than the plugin's lowest, and `composer.json` pins none (F46; notice `php_differs`) | `This system builds with PHP 8.3, and wp-rocket supports PHP 7.4 or later: Composer may pick libraries that need the newer PHP, and then the plugin fails on sites with an older one.` |
| T1b | System build, Composer's PHP is newer than the lowest, and `composer.json` pins one above the lowest (F46; `php_differs`) | `wp-rocket supports PHP 7.4 or later, but its composer.json makes Composer pick libraries for PHP 8.2: the plugin may fail on sites with an older one.` |
| T2 | The same, older (`php_differs`) | `This system builds with PHP 7.4, but wp-rocket needs PHP 8.0 or later at this commit: the build may fail, or the zip may lack what it needs.` |
| T3 | After T1 or T2 (notice `container_advice`), naming the PHP the container would use (§3.7) | engine usable: `To build with PHP 7.4, add --container (<engine> is ready).` · else: `To build with PHP 7.4, <add>.`, *add* below |
| T4 | System build of untrusted code (`container_advice`): in the question before its `Commit:` line, there a line for each sentence; when nobody can be asked, after the refusal; with `--trust-fork`, before the build commands | usable: `Safer: add --container. ` *tail* · else: `Safer: <add>. ` *tail*. A plugin with private libraries, after the tail: ` They also get the 3 private libraries backwpup needs, with their history, and could send them out.` |
| T5 | The question for a system build | unchanged, with T4 in it |
| T6 | The question for a container build: replaces `Building it runs … trust this code.` (`that fork's` for a PR, `that code's` for the other two) | `Building it runs that fork's npm/composer scripts in a container: they cannot read your files,\n   keys or token, but they can reach the internet, your network and services on this machine.\n   The zip holds this code: continue only if you trust it on the sites you install it on.` |
| T7 | One line more in T6 if the plugin has private libraries (P7.2) | `It also gets the 3 private libraries backwpup needs, with their history, and could send them out.` |
| T8 | A container build of untrusted code, before its private libraries are fetched: also with `--trust-fork` and in Node.js (a `BuildEvent::Warning`; P7.1) | `This code gets the 3 private libraries backwpup needs, with their history, and could send them out.` |
| T9 | `container true`, but apvm runs in a container (notice `container_not_nested`) | `Note: apvm runs in a container itself, so it builds here` |
| T10 | Before an image is made (notice `container_image`; numbers from §3.3, only what is missing). It does not ask (D16) | `Making the build image, once: about 90 MB to download, 370 MB of disk while it is made, 210 MB kept by <engine> (apvm container clean removes it)` |
| T11 | Container build, no usable `Requires PHP` in the plugin's main file (a `BuildEvent::Warning`) | `wp-rocket does not say which PHP it needs (no usable 'Requires PHP' in wp-rocket.php): building with PHP 7.4, the oldest a container can have` |
| T12 | Core's three refusals of untrusted code, container build: replaces `on this machine with your permissions` | `in a container, where they cannot read your files, keys or token but reach the internet and your network` |
| T13 | Help of `--trust-fork`: replaces its last sentence (`Building runs that code's own … not a sandbox.`) | `Building runs that code's own npm/composer scripts: on the system with your permissions, only without well-known credential variables (GITHUB_TOKEN, SSH_AUTH_SOCK, …); with --container away from your files, keys and token, but not from your network.` |
| T14 | Windows, system build of a plugin that has none there (Imagify; `PlatformUnsupported`) | the error's last sentence, also in Node.js: `Build it in a container, on macOS or Linux, or in WSL (Windows Subsystem for Linux).` The CLI adds a line (`container_advice`): usable: `Add --container (<engine> is ready).` · else: `<Add>.` |
| T15 | Windows, system build of a plugin that is packaged in another way there: only WP Rocket (`Builder::has_windows_way`; `container_advice`) | `On Windows apvm packages wp-rocket in a way of its own. For the build that macOS and Linux make, ` + usable: `add --container (<engine> is ready).` · else: `<add>.` |
| T16 | A container build whose engine cannot limit memory, processes or both (F73), after its container started and before the sources go in (a `BuildEvent::Warning`) | `podman cannot limit memory and processes of a build where it runs its containers (it has no control groups for that). A build step that runs wild can use up all of that machine's.` · untrusted code, second sentence: `This code could use up all of that machine's, by mistake or on purpose.` |

***add*, without a usable engine** (T3, T4, T14, T15 alike); whoever follows it can build:

| | Text |
|---|---|
| Installed, but stopped, slow, broken or without permission | `add --container (<engine> is installed, but gave no usable answer in time: check that it runs)` |
| None, or only a Podman that is too old | `install Docker, or Podman 4.0 or later, and add --container` |
| The same, of a chosen `container-engine` | `install docker` or `install podman 4.0 or later`, then `, or choose no engine (apvm config unset container-engine), and add --container` |
| `docker` works with another engine (E14), and no usable Podman | `install Podman 4.0 or later, or let docker work with Docker (DOCKER_HOST, docker context), and add --container` |
| The same, `docker` chosen | `let docker work with Docker (DOCKER_HOST, docker context), or choose no engine (apvm config unset container-engine), and add --container` |

- T1–T4 only for builds that really run commands: never for a cache hit or a release download. Only the question about a fork's PR comes before anybody knows of a cache hit, and has T4 all the same. T1, T1b and T2 come with P1.3, without advice. A pin that is not above the lowest: no T1. T2 whatever is pinned: the older PHP runs the build's scripts.
- **No advice (T3, T4, T14's line, T15) where it cannot be followed or was declined:** apvm inside a container; `--no-container` typed; the plugin has no container build; a `container-engine` that is neither of the two (E16). No T3 after T1b: the pin holds in a container too. No T3 either if the container's PHP would be the system's, or if there is none for the plugin (E10). The PHP warning itself stays in all of these.
- **BackWPup, two limits:** T3 and T4 come also when apvm has no token that can read its private libraries, and for versions before 4.1.1 (P7.2): the container build then fails, for the token with an error that says so. Neither is checked, nor can be for sure where the advice is made: only GitHub knows what a token may read, a question about code of others comes before the clone, and the version of a BackWPup build is what was typed, or `9.99.99`.
- `--trust-fork` with a container: nothing more than T8 and T16.
- T4 is told once per command: not again after a question that had it, and nothing in its place (one advice per build). JSON and the run log have what the question said too.
- **Windows** (asked for by the user): T14 and T15 follow the same rules as T3 and T4 for when there is no advice. One advice per build: T4 before T3 before T15, as all three say `add --container`; the PHP warning itself always stays. T14's line comes with the error, whoever's code it is, but not for `release:…`, which `--container` would not help; a container build of Imagify works on Windows, as only system builds ask `ensure_platform_supported` (P4.1).

### 2.3 Node.js (parity)

- `Apvm.create({ container?: boolean, containerEngine?: 'docker' | 'podman' })`: that instance's defaults (it never reads `config.json`, as today). `container?: boolean | null` in the options of `build`, `warmCache`, `installBuild`, and in the last argument of `buildFromPr`, `buildFromBranch`, `buildFromTag`, `buildFromCommit` (not `downloadRelease*`). `buildFrom*()` refuses any other key there, and a call that builds refuses `containerEngine`: neither may end in a build elsewhere than meant.
- **Inside a container** the instance default behaves like the CLI's config: it builds there (`output.container` is `null`). Only the option of one call is refused (E1).
- `output.container: { php: string | null, engine: string | null } | null`. `BuildPhase.PrepareContainer`. Event `container_image` with `image: { engine, download, peak, kept }`, in bytes.
- `await apvm.containerStatus()`, `await apvm.cleanContainers({ dryRun?: boolean })`: §2.1's `apvm container status` and `clean`, for the engine of that instance (`containerEngine`). The status resolves without an engine too (`problem`), the clean-up rejects (`ContainerUnavailable`; for E1 and E2 with a text of its own, as in the CLI). Any other option, and a `dryRun` that is no boolean, rejects with `InvalidArg`: a misspelled one must not remove anything.
- `err.code`: `ContainerUnavailable` (E1–E4, E14–E16), `ContainerFailed` (the rest), with `err.reason` and `err.engine`. `AbortSignal`, `process.exit()` and a worker's end stop the container (F13).
- **No advice** in results, events or errors: README and type comments say when a container is the better choice.

### 2.4 Errors

`apvm_container::Error`, one variant each; in core `Error::Container { error, untrusted }`. JSON `error.code`: `container_unavailable` (E1–E4, E14–E16), `container_failed`. `<detail>` is the engine's own message, escaped, last 2 000 characters, with the user and password of an address as `[REDACTED]` (engines repeat `DOCKER_HOST` and `CONTAINER_HOST`). apvm never runs `sudo`.

**No text sends untrusted code to the system.** The messages below do not name `--no-container`. The CLI adds one sentence of its own, only if the code is trusted: `Or use --no-container: it builds on this machine, with your permissions`. E1 and E12 come before trust is known: they carry their own words. The core's texts name no CLI option, as Node.js shows them too.

| | `reason` | Text |
|---|---|---|
| E1 | `insideContainer` | `apvm runs inside a container, where it does not start another one: build here, without asking for a container` |
| E2 | `noEngine` | `a container build needs Docker or Podman, and neither is installed (looked for 'docker' and 'podman' on PATH). Install one (Docker Desktop, OrbStack, Docker Engine, Podman) and try again`; one engine chosen: `the chosen container engine <engine> is not installed ('<engine>' is not on PATH): install it, or choose no engine` |
| E3 | `notRunning` | `<engine> is installed but does not answer: <detail>` + `Start it (Docker Desktop, OrbStack or Colima: open or start it; Linux: sudo systemctl start docker; Podman on macOS or Windows: podman machine start) and try again` |
| E4 | `noPermission` | `your user may not use Docker (no access to its socket): <detail>` + `Add yourself to the 'docker' group (sudo usermod -aG docker "$USER", then log in again; members of it can become root), or use rootless Docker or Podman` · macOS: `Docker Desktop, OrbStack and Colima serve the user who started them: start yours, or use Podman` · Windows: `Ask an administrator to add you to the 'docker-users' group, then log in again, or use Podman` |
| E5 | `image` | `the build image could not be made (<engine>, PHP <v>): <detail>` + download limit: `Docker Hub limits downloads per network: try again later, or log in (<engine> login)`; network: `It needs the internet once, for docker.io, dl-cdn.alpinelinux.org and getcomposer.org`; certificate: `Your network replaces TLS certificates, which the container does not trust`; disk: as E8; else nothing |
| E6 | `start` | `the container could not be started: <detail>`; with Podman's `duplicate mount destination` (F36) also: `A line of 'mounts' in containers.conf puts something in a place where apvm has a folder of the container's own: take it out, and try again` |
| E7 | `cutOff` | `'<step>' was cut off: ` + `the connection to the engine ended before the command did. A relay or proxy in between does that, such as the one of Windows from 127.0.0.1 to WSL 2: connect without it (an ssh:// address), or run apvm where the engine runs` (F74, `CUT_OFF`). While an image is made, the second part is the `<detail>` of E5; while the container is looked at or the sources go in, that of E6 |
| E8 | `diskFull` | before anything is told or made: `the engine's disk has <n> free (<path>), and making the build image needs <m>: <image> for the image, and 1.1 GB that stay free for the build. Free some space (<engine> system df shows what uses it)`; during: `the build was stopped: less than 1 GiB is free on the engine's disk` |
| E9 | `died` | `the container ended during '<step>'`; a step with exit 137: `'<step>' was killed, most likely for memory (limit 4 GiB, or less in the engine's virtual machine)`; without that limit (F73) in brackets: `the engine cannot limit it here, so its machine had none left` |
| E10 | `phpUnknown` | `<plugin> needs PHP <a> at this commit, and this apvm has containers for 7.4 to 8.5: update apvm` |
| E11 | `badResult` | `the build did not deliver a usable zip: <why>` (none or several for a pattern, over 256 MiB, refused by the zip check) |
| E12 | `notSupported` | `<plugin> cannot be built in a container yet. Leaving out the container builds it on this machine, with your permissions: only for code you trust` |
| E13 | `hostMounts` | `<engine> gives every container something of this machine: <paths, five at most>. A build of code of others does not start with that: take it out of 'volumes', 'mounts' and 'devices' in containers.conf, or out of mounts.conf, and try again` |
| E14 | `notDocker` | F63. A Podman: `docker works with Podman here, not with Docker, and a container build would lack a part of what keeps it apart from this machine: use Podman's own program (install 'podman', or choose it), or let docker work with Docker (DOCKER_HOST, docker context)`; another: `docker works with another engine here, not with Docker (<name>), and a container build needs Docker or Podman: install one of them, or let docker work with Docker (DOCKER_HOST, docker context)`; none told: `docker does not tell which engine it works with (one for Windows containers does not either), and a container build needs …` (the rest as before) |
| E15 | `tooOld` | F62: `podman 3.4.4 is too old: container builds need Podman 4.0 or newer, or Docker`. One that tells no version: E3, `its version is not known: <what it said>` |
| E16 | `unknownEngine` | `container-engine` names neither: `the chosen container engine is neither docker nor podman: choose one of them, or no engine`. Only once an engine is needed: no release and no cached build fails for it. For E2, E14 and E16 the CLI adds the command (`engine_advice`) |

A failing build command stays `Error::Build` / `build_failed` with its stderr. In a container that text is made harmless first (`shown::output`), after apvm's own credentials were taken out:
- Control characters except newline and tab become `\u{…}` (`\r\n` counts as newline), so a script cannot drive the terminal (OSC 52, title, clear).
- Progress (curl, npm) that a lone `\r` lets later text overwrite is left out, as on a terminal. Text that is overwritten only in part, a long error by a short word, stays whole on a line of its own: nothing is hidden that a terminal would show.
- The user and the password of an address become `[REDACTED]`. Escaping gives no control back, so no limit and no Ctrl-C stops it: the work has to be linear (tested with megabytes of the worst patterns). A user ends before the first `/`, `?` or `#`: `https://registry.npmjs.org/@scope%2fname` stays. An engine's `<detail>` keeps the stricter rule, up to the last `@`: there an address is often a malformed one, with a password that holds such characters.

 System builds keep their text: such a script runs as the user and can write to the terminal anyway.

## 3. Design

### 3.1 Who does what

| Host (unchanged code) | Container |
|---|---|
| resolve, trust question, cache lookups, locks, clone with the token, checkout, identity check, version rewrite (`--ver`) | the builder's setup and build commands |
| fetch the result, check it, license embedding, cache write, delivery | nothing else: no hook, no host path, no environment of the host |

**The engine is asked in one place: `build_checked_out`** (F41), so never when the cache has everything. There: read `Requires PHP` → engine → private libraries (P7.1) → image (cost told first) → container → sources in → commands → zips out → container ends → zips checked. Price: a missing engine shows after the clone (seconds); E1 and E12 need no engine and come first. The advice of §2.2 may ask whether an engine is there; it never does for a build served from the cache.

### 3.2 Crate `container` (`apvm-container`)

A leaf like `apvm-process`, its only `apvm-*` dependency (a test guards it). It knows engines, images and containers, not plugins. Core uses it; the CLI and napi reach it through core's re-export (`apvm_core::container`).

```rust
pub enum Php { V7_4, V8_0, … V8_5 }                        // P1.2: Display, ALL, digest(); Php::at_least(7, 2) -> Some(V7_4)
pub fn inside_container() -> bool                           // P1.2, §3.6
// engine.rs, error.rs, shown.rs, held.rs: P2.1
pub enum Kind { Docker, Podman }                             // name(), Display, ALL
pub enum Presence { Usable(Kind), Silent(Kind), Absent { wanted: Option<Kind> }, Foreign { wanted: Option<Kind> } }
pub async fn presence(wanted: Option<Kind>, credentials: &[&str]) -> Presence // for advice: at most 1 s in all, never an error
impl Engine {
    pub async fn find(wanted: Option<Kind>, credentials: &[&str]) -> Result<Self>;
    pub fn kind(&self) -> Kind;
    pub fn context(&self) -> Option<&Shown>;                 // unless `default`
    pub fn address(&self) -> Option<&Shown>;                 // `unix://…`, `ssh://…`, without the user; None: not sure
    pub fn is_elsewhere(&self) -> bool;                      // is, or may be, another machine: it gets the sources
    pub fn command(&self) -> tokio::process::Command;        // the only way to run its program
}
pub struct Shown;                                            // text of others, escaped: Shown::text (several lines), Shown::line (a name)
pub fn output(raw: &str) -> String;                          // what a step printed, of any length: §2.4
// a container that lives as long as its stdin is held
impl Held {
    pub async fn start(engine: &Engine, purpose: &str, args: &[String], ready: &str, wait: Duration) -> Result<Self>; // until it prints `ready`
    pub fn name(&self) -> &str;                              // apvm-<purpose>-<pid>-<8 random hex>
    pub fn exec(&self, options: &[&str], command: &[&str]) -> tokio::process::Command;
    pub async fn ended(&mut self, wait: Duration) -> Option<Exit>; // Exit { code: Option<i32>, last_line: Shown }
    pub async fn finish(self);                               // closes stdin, waits at most 10 s
}
// image.rs
impl Engine { pub async fn missing(&self, php: Php) -> Result<Option<Cost>>; }  // None: the image is there
impl Engine { pub async fn image(&self, php: Php) -> Result<Image>; }           // makes what is missing
// run.rs
pub struct Limits { time, free, idle }                       // Limits::of(build's time limit)
pub struct Unlimited { memory, processes }                   // F73; Display: `memory and processes`
impl Engine { pub async fn start(&self, image: &str, limits: Limits) -> Result<Container>; } // removes leftovers first
impl Container {                                             // on top of Held
    pub fn added_mounts(&self) -> &[Shown];                  // what Podman's settings put in, F36; empty for Docker
    pub fn unlimited(&self) -> Unlimited;                    // the limits it does not have, F73
    pub async fn exec(&self, dir: &str, command: &str, most: usize) -> io::Result<Ran>; // Ran { ended, stdout, stderr, stderr_cut }
    pub async fn put(&mut self, tar: File) -> Result<()>;
    pub async fn find(&mut self, dir: &str, glob: &str) -> Result<String>;             // the one file's name
    pub async fn get(&mut self, path: &str, to: File, most: u64) -> Result<u64>;
    pub async fn ended(&mut self) -> Option<End>;            // Deadline | DiskFull | Other(status); waits up to 3 s
    pub async fn failure(&mut self, step: &str, ended: Ended) -> Option<Error>;   // None: the step's own fault
    pub async fn finish(self);
}
// upkeep.rs
pub async fn status(wanted: Option<Kind>, credentials: &[&str]) -> Status;         // never fails
pub async fn clean(wanted: Option<Kind>, credentials: &[&str], dry_run: bool) -> Result<Cleaned>;
```

`credentials` are the names core passes in (`CREDENTIAL_ENV_VARS`). `Held::start` itself gives `run` the options `-i --rm --pull=never --privileged=false --name … --label dev.apvm.container=1`; `args` is the rest.

**Every engine command** is made by one function: without `DOCKER_DEFAULT_PLATFORM` (often `linux/amd64` on Macs: a slow emulated build) and without `credentials` (GitHub, npm and Composer tokens) and without `SSH_AUTH_SOCK`, which stays only if the engine's address starts with `ssh://` (until `find` knows that a Podman can be used, only `CONTAINER_HOST` tells its address); with `DOCKER_HOST`, `DOCKER_CONTEXT`. Only what Docker and Podman share: `ps`, `info`, `pull`, `image inspect|ls|rm|prune`, `run`, `exec`, `commit`, `rm`.

**Finding the engine:** `docker`, then `podman` on `PATH` (`which`); usable = `<engine> ps -q --filter label=dev.apvm.none` ends with 0, all questions to an engine within 10 s. The first usable one wins; if none is, the error is about the first installed one, but after E14 about Podman, if that is installed: its own program is the way out. A configured engine is the only one tried. E4 = Docker's own words `permission denied while trying to connect to the docker …` (`API`, before 29 `daemon socket`); other failures are E3, also `permission denied` about another file, as the advice of E4 leads to a group as powerful as root. For advice (`presence`) E14 and E15 count as "none": to start such an engine helps nobody. Never a socket path or API client of our own: the CLI knows contexts, Desktop, OrbStack, Colima, SSH and rootless setups.

**Its kind** comes from the program, not its name (F42), and for Docker also from the server, asked last (F63: what does not say that it is Docker is not used). Podman is asked last whether its program is a remote one (F66: `podman version`; one that does not say is E3, so never "ready"), and `Engine::run`, the one way to start a container, then leaves out what that does not have and begins with `--remote`. The program: `<engine> --version`, stdout starts with `podman` → Podman, with `Docker` → Docker, else what its name says. It decides the options of `run`, the name in every text, and that only Docker is asked for its context and address (F47).

**Where it is:** `find` ends with that for a remote Podman, as the sources go there (`Engine::locate`). In Podman's order (F70); if not sure, it has no address but is `is_elsewhere`: both variables with a Podman 4, a connection that is not listed, a list that fails or has no default. Texts: `podman at ssh://…`, `podman, remote, address unknown`; `apvm container` has `Address:`, JSON and Node.js also `remote`. `ssh://` at a loopback address is a Podman machine and counts as this one; `tcp://` there may be a tunnel, and is named.

### 3.3 Image

Three shell scripts as `include_str!`; no Dockerfile, no builder: `docker build` keeps a cache on the disk that cannot be removed without risk for the user's own (F30), and `docker` installations without buildx exist. `run` + `exec` + `commit` is the same everywhere and leaves nothing.

```sh
# base.sh → localhost/apvm-build:<hash>-base, from docker.io/library/alpine@sha256:…
set -eu; umask 022 # Docker's exec has umask 0
apk upgrade --no-cache
apk add --no-cache bash ca-certificates curl git nodejs npm patch rsync setpriv tar unzip zip
curl -fsSL -o /usr/local/bin/composer https://getcomposer.org/download/2.11.4/composer.phar
echo "564e8ef1c09f08d3e3244b652e61379ee5153a8ea014debce0490ac9f81ec8de  /usr/local/bin/composer" | sha256sum -c -
chmod 755 /usr/local/bin/composer
adduser -D -H -u 1000 -h /work/home build
mkdir -p /usr/local/etc/php/conf.d
install -d -o build -g build -m 0755 /work
# and the filter /usr/local/lib/apvm/no-userns.bpf (§3.4); setpriv gets mode 0711
```

```sh
# php-out.sh, in docker.io/library/php@sha256:… (<version>-cli-alpine): PHP with its own libraries, as a tar on stdout
set -eu; umask 022 # Docker's exec has umask 0
exec 3>&1 1>&2
apk add --no-cache patchelf
mkdir -p /opt/php/bin /opt/php/lib /opt/php/ext
cp /usr/local/bin/php /opt/php/bin/php
cp "$(php -r 'echo ini_get("extension_dir");')"/sodium.so /opt/php/ext/
for b in /opt/php/bin/php /opt/php/ext/sodium.so; do ldd "$b" 2>/dev/null; done | awk '$2=="=>"{print $3}' | sort -u | while read -r l; do cp -L "$l" /opt/php/lib/; done
ld=$(ls /lib/ld-musl-*.so.1); cp -L "$ld" /opt/php/lib/
patchelf --set-interpreter "/opt/php/lib/${ld##*/}" --set-rpath /opt/php/lib /opt/php/bin/php
patchelf --set-rpath /opt/php/lib /opt/php/ext/sodium.so
for l in /opt/php/lib/*.so*; do case $l in */ld-musl*|*/libc.musl*) ;; *) patchelf --set-rpath /opt/php/lib "$l";; esac; done
size=$(tar -C /opt -cf - php | wc -c)
tar -C /opt -cf - php >&3
echo "apvm: $size bytes" >&2
```

```sh
# php-in.sh <size>, in the base image, that tar on stdin → localhost/apvm-build:<hash>-php7.4
set -eu; umask 022 # Docker's exec has umask 0
cat >/opt/php.tar
[ "$(wc -c </opt/php.tar)" -eq "$1" ] || exit 0 # no last word: cut off
tar -C /opt -xf /opt/php.tar; rm /opt/php.tar
ln -s /opt/php/bin/php /usr/local/bin/php
printf 'extension=/opt/php/ext/sodium.so\nmemory_limit=-1\n' > /usr/local/etc/php/conf.d/apvm.ini
php -r 'exit(extension_loaded("sodium") ? 0 : 1);'
composer --version
```

Each ends with `echo 'apvm: done' >&2`; without that line it counts as cut off, whatever its exit status (F74). The size of the tar is checked on both ways too (F76).

- The official PHP binary is taken out of its image with its own libraries and loader, so PHP 7.4 (from Alpine 3.16) runs beside a current Node on a current Alpine, and all versions share the base. `ldd` of musl takes one file at a time.
- **Each step:** `pull -q <image@digest>` (Alpine and PHP only); `run -i --rm --pull=never --privileged=false --name apvm-image-<pid>-<8 random hex> --label dev.apvm.container=1 <image> sh -c 'echo up; read -t 3600 -r _'` (a `Held`; the hour is for F48); `exec` the script; `commit [Podman: -q] --change 'LABEL dev.apvm.image=<hash>' --change 'LABEL dev.apvm.container=' --change 'CMD ["sh"]'`; close stdin. So a killed apvm leaves no container here either. The PHP tar goes through a file without a name of the host (24–48 MB). `run` also has `--user 0:0` and, for Podman, `--env-host=false --unsetenv-all --env PATH=… --read-only=false`: `containers.conf` could write the host's environment into the image.
- **No proxy gets into an image** (F35): a container that becomes one is started with all ten proxy variables empty. PHP needs no network there. For the base, a first container of Alpine tells which proxies the engine gives (`exec … env`); if any, a second one becomes the image, and gets them only for its `exec`, through `--env APVM_PROXY_<n>` without a value: they are in no argument that `ps` shows.
- **`pull` and `commit` are not stopped half-way** (F50): no Ctrl-C and no `ProcessScope` reaches them, they outlive a killed apvm, and given up they have 60 s more. Once apvm was killed nothing limits them but the engine: a stalled download was seen to run for over 400 s. Whole, their image is used or removed the next time.
- **Two apvm at once** may both make the image; the last one's tag stays (F33); who finds the image there just before its `commit`, or after one that Docker refused (`already exists`, two at the same moment), takes that one. An image that is not there right after its `commit` is E5, never a success. If `run` fails after a good `pull`, both are done once more (F43: the other one's clean-up came between). No lock file.
- `<hash>`: first 12 hex digits of SHA-256 over the three scripts, the commit options and the digests. A new apvm with other files makes a new image. Digests are the multi-arch index digests of Docker Hub.
- **Cost, told before the first byte:** one table in `image/cost.rs`, in MB (10⁶), from F32 with a margin, download / peak / kept: base 56 / 190 / 168; PHP 7.4 34 / 195 / 37, 8.0 39 / 205 / 40, 8.1 43 / 235 / 50, 8.2 44 / 240 / 50, 8.3 45 / 250 / 52, 8.4 49 / 265 / 55, 8.5 52 / 315 / 65. With both missing: download and kept add up, peak = max(base peak, base kept + PHP peak). Shown rounded up to 10 MB. One table for amd64 and arm64; Podman needs less. CI measures it (P6.1b).
- **Enough space?** Only where it can be known: Linux, engine address `unix://` (Podman: `.Host.ServiceIsRemote` false), `info`'s `.Name` is this host's name, the folder exists here: `.Store.GraphRoot`, `.DockerRootDir`, or with the system's containerd (F51) `root` of `/etc/containerd/config.toml`, else `/var/lib/containerd`. Free space there (`rustix::fs::statvfs`) under the peak + 1 GiB (what process 1 keeps free): clean up, old images too, and ask again; then E8. Anything unknown: no check, no guess.
- **Updates:** pinned: Alpine, PHP, Composer; bumped with each apvm release (checklist, P8.1). Not pinned: Alpine's packages (its mirror keeps only the newest). PHP 7.4 and 8.0 get no fixes any more: acceptable, as it runs only in here, on code that is run anyway.
- **Clean-up**, best effort, at most 60 s, failures only logged at debug; never `image prune` (F49), never `-f`. A pinned image is removed as soon as its container ended, so before the image with PHP is there: once it is, nothing would be made and nobody would look. After making, also after a failure, and in `container clean`: the images this apvm has just committed, by their id, if another one took the name; apvm's images without a name (`image ls -q --filter label=dev.apvm.image --filter until=600s --filter dangling=true`; F33. Younger ones stay for the next time, also with the old images: one that is just being committed has no name for a moment); then each of this apvm's pinned digests that the engine has and whose `.RepoTags`, without entries that contain `@sha256:`, is empty (F34) is removed by digest. So an interrupted making leaves the pulled image (PHP 7.4: 108 MB) only until the next making or `clean`. An image with a real tag is the user's and stays (Docker then also lists it by its digest); one that somebody pulled by exactly this digest and never tagged goes too (it can be pulled again). Never anything else without apvm's label. **The label does not make it apvm's** (F60): with a name it counts only if apvm gives such names (`<12 hex digits>-base`, `-php<version>`), and without one only if three things hold, else it is the user's: the containers' label is empty, as a making leaves it (`docker commit` of a container copies its value); it has no name with a digest; and its history is as long as its label `dev.apvm.history` says, which a making sets to a constant (F71). That is asked with `image inspect` and `image history`, not with a filter (F69); what is not told about stays.
- **Old images** (label `dev.apvm.image` with another hash) made more than 24 hours ago are removed at each container build, once its image is there and before its container starts (not after it: a slow engine would use up the time limit of a finished build), unless in use: PHP images first, then the base (F44), which stays with a PHP image that is in use. The engine tells the age (`--filter until=86400s`). So an update costs the old image's space only until the first container build; a CLI and an npm package of different versions make theirs anew at most once a day.

### 3.4 Container

`container/src/run.rs` has the arguments of `run` and `exec`, each with its reason, and `run/tests.rs` pins them. In short: root without capabilities as process 1, the steps as user 1000 with `--privileged=false`, `no-new-privileges`, a read-only system, `/work` as the container's own volume, 64 MB of `/tmp`, 4 GiB of memory without swap, 2 048 processes, networks and namespaces of its own (F36). A step is `setpriv --seccomp-filter … sh -c 'umask 022; cd -- "$1" || exit 1; shift; <command>' sh <dir>` with `HOME`, `TMPDIR`, `CI=1`: `cd` and not the engine's `-w`, as the folder may be a link by then, which engines have followed out of a container (CVE-2024-21626).

**No user namespace in a container** (F15): every `exec`, apvm's own too, starts with `setpriv` of the image, which loads a filter of 17 instructions: `unshare` and `clone` with `CLONE_NEWUSER` are refused, `clone3` and 32-bit calls do not exist (as in Docker's profile). Filters add up, so it cannot be weaker than the engine's own, and no file of this machine is needed. `setpriv` cannot be read by the steps, so that none gets hold of it before the filter is on. Rejected: Docker's whole profile with `--security-opt seccomp=<file>`: it replaces Podman's own, and the file would have to be where Podman runs, maybe another machine.

Process 1 is `container/src/keeper.sh`, a part of apvm (changing it needs no new image). It lives as long as apvm holds its stdin. It ends by itself at the deadline, when the disk gets full, when it cannot look at the disk any more (a step used up all processes), and when no sources came within 10 minutes (a container that nobody holds, F48). The steps, another user, cannot touch it (F15).

- **What it protects, to be said truthfully everywhere** (README, skill, npm README). A script cannot read this machine's files, environment, keys, apvm's token and cache. It can: read the sources it was given; send them out; reach the internet, the local network, other containers and services on this machine (their open ports; on macOS and Windows most likely also those for `127.0.0.1` only, F14; on a cloud server probably its metadata service); put anything into the zip. **From the engine's own settings** it also gets proxy addresses, maybe with a password, and, with Podman, what `volumes`, `mounts` and `devices` in `containers.conf` or `mounts.conf` name: `added_mounts()` tells it before the sources go in, and code of others is refused then (E13, P4.2). **It also sees** in `/proc/self/mountinfo` where the engine keeps the container: with a rootless engine a path below the user's home, so the user's name.
- **Three layers against leftovers:** the pipe (F13); the deadline (build limit + 60 s, without a limit 24 h) for a remote engine whose connection dies unnoticed, and the 10 minutes for a container that missed the end of stdin (F48); at the next container build and in `container clean`, `rm -f -v` of apvm's containers (label **and** a name that `Held` gives, `held::purpose_of`: F60) that ended, and of those `created` or `initialized` more than an hour ago (F48: the engine's program was killed while one starts, by a hanging engine's time limit or by others; younger ones may be another apvm's) (`-v`: F19). The volume of a Docker container has the label `dev.apvm.volume=<time>`, and one without a container for an hour goes too (F56), if Docker named it (64 hex digits): tools that copy volumes copy labels. A container that its `run` let go of is removed by name when `ended` or `failure` is asked.
- **Cancel:** the clients start through `apvm_process::spawn`; a dropped future kills them, which ends a running container. No clean-up command has to run. **While a container starts, its `run` is not stopped** (F48): it has a process group of its own (Ctrl-C) and is in no `ProcessScope` (`process.exit()`), so that the end of apvm only closes its stdin. A start that is given up goes on in a blocking task, which waits until the container runs, closes stdin and waits for the end, 60 s at most; the CLI's exit waits 2 s for it. A start that takes too long gets 10 s more and is then killed. What cannot be solved, as nobody is left to act: apvm ends in that moment and the engine hangs (the client stays until the engine answers or stops), or Docker misses the end of stdin (process 1 ends after 10 minutes without sources).
- **Step limit:** dropping the `exec` client does not stop the process inside; the build then ends and the container with it.
- **All processes used up** by a step: process 1 cannot start `stat` any more; bash tries for 15 s and ends, with the container (lab).
- **Limits are for accidents:** memory 4 GiB without swap and 2 048 processes are real limits, where the engine can set them. The container starts with both; one that the runtime names when it refuses is left out, and it is tried again (F73). What holds is then read in the container (Podman) or asked with `docker info`, and T16 tells what is missing, before the sources go in. Code of others is not refused for that, as limits keep nothing apart. Disk is not: engines have none for a volume, so a hostile script can fill the engine's disk for some seconds (F38) until process 1 sees it; then all of it is deleted. The docs say so.

### 3.5 Sources in, zips out

- **In:** a tar stream to `exec -i --user 1000:1000 <name> sh -c <UNPACK of run.rs> sh <size>`, which makes `/work/home` and `/work/tmp`, unpacks, and ends as cut off when fewer bytes came (F76; `dd` counts them on the way, as `/work` need not hold the tar too). **This `mkdir` makes the `HOME` and `TMPDIR` of the steps**; nothing else does. The tar is made by `build::sources::pack` (`core/src/build/sources.rs`; `tar` 0.4.47, writing only) in a file in the build's private workspace that is gone once closed (on Windows its name is seen until then: close it before the workspace is removed): `/work/<clone dir>/…` of the work tree without anything named `.git`, plus a new `.git`. Links as links, never followed; owner 0; mode 0755 or 0644, times kept (a zip holds them). Where git says that the disk keeps no executable bit or no links (`core.fileMode`, `core.symlinks`: Windows), both come from the commit.
- **`.git` is a new one with the built commit only:** its objects (`pack-objects --revs`, cut off as for `--depth=1`), `HEAD` on the same branch or detached, `shallow`, `read-tree`, and the name of the one tag that `git describe --tags --exact-match` gives (an annotated one without its text). Put together, not fetched: a fetch writes this machine's path into `FETCH_HEAD`, and `git init` copies the user's template with its hooks. The scripts have internet access, and a `--repo` clone holds every local branch. Composer writes the branch into the zip and BackWPup needs the commit hash, so there must be one. No remote, no reflog.
- **One difference to a system build:** Composer writes the root package's version into `vendor/composer/installed.php`, which Imagify's zip keeps. With a tag at the commit it is the same (`v2.3.5`). Without one, for a detached commit or a feature branch, Composer names the nearest main branch it finds (`dev-develop`) on the system; in the container it finds none and writes `dev-<sha>` or `dev-<branch>`. Accepted: the same text would need the name of another branch, which may be private in a `--repo` clone.
- **Out:** `find` asks `find <dir> -maxdepth 1 -type f -name <glob> -print0` and takes exactly one name, checked again on the host: 1–200 characters of `A-Za-z0-9._+-`, not starting with `.` or `-`, matching the pattern (only `*` has a meaning). `get` = `cat <path>` into a new file on the host, stopped at 256 MiB, the zip check's own limit, and after 10 minutes (a pipe in the zip's place). All are arguments, none is part of a shell's text. No archive of the container's making is unpacked.
- **Check of the zip** before it is cached or delivered: `staging::inspect`, as `commands/licensed.rs` uses it, which refuses `..`, several root folders and whatever is no plugin. For a container build also refused: links (there only a warning) and another root folder than the builder's `plugin_slug`.
- **How a command ended** (F74; `run/ended.rs`): no exit status 0 is believed. `Container::command`, the one way into the container, puts a shell around every command, which ends with 113 in place of 0; so 0 means cut off (E7), everything else is the command's own status. A command's own 113 becomes 114 and a line on stderr, which are turned back. The command is an argument of that shell, not its text: no `exit`, `exec`, `set -e`, open quote or heredoc of a step gets out. A step can lie about itself, as it could with `exit 0`. **What comes back may be cut off although the command ran to its end:** `find`, the mounts and the unpacking therefore end with `apvm: done` on stdout, and `get` compares the zip with its size, which comes on stderr. The image's scripts keep their last word (§3.3).
- What a step prints is kept to its last 4 MiB per stream (F24), and shown only on failure: credentials removed as today, then escaped (§2.4).

### 3.6 Inside a container?

Only on Linux, and only if `/etc/hosts`, `/etc/hostname` or `/etc/resolv.conf` is a mount (`/proc/self/mountinfo`). Then yes if any of:

- the source of that mount has an engine's folder in it: `/docker/containers/`, `/overlay-containers/`, `/kubelet/pods/`, `/executor/` (BuildKit), nerdctl's;
- `/.dockerenv` or `/run/.containerenv` exists without `/run/WSL` (F16: exports keep these files);
- `KUBERNETES_SERVICE_HOST` is set.

The variable `container` is no sign. So GitHub's container jobs, devcontainers and Kubernetes count; OrbStack machines, WSL, LXC and VMs do not. A pure function over a struct of these facts, a thin reader beside it. No switch to override it: a false yes still builds on the system.

### 3.7 The plugin's lowest PHP

**Each plugin has its own.** It is the header `Requires PHP:` of the plugin's main file **in the checkout**, never a number in apvm: a branch that raises it is built with the higher PHP without a new apvm. Read with `apvm_sites`' `PluginHeaders::parse` (WordPress's own rules; made `pub`), then as `version_compare` takes it there, as major.minor: `8` and `8.` are 8.0, `8.1+` and `8.1 or later` 8.1; one that does not start with a digit (`>=8.1`) lets every PHP pass, so it counts as missing. New builder method `main_file() -> Option<&'static str>` (default `None`): `wp-rocket.php`, `imagify.php`, `backwpup.php`.

**The container's PHP** is the first of `Php::ALL` that is not lower (`Php::at_least`; none: E10). Only when the header is missing or unreadable is there nothing to go by: then the constant `PHP_IF_UNKNOWN` (`Php::V7_4`, the oldest one, so that the zip runs on the most sites), and the warning T11. A pin (F46) plays no part in this choice: it says what Composer picks for, not what the build's scripts run with.

**PHP of a system build:** `composer --version --no-ansi --no-plugins`, line `PHP version X.Y.Z` on stdout or stderr (F40); without that line `php --version` (no quotes, which `cmd` would change). Run as a step runs (same shell and environment), but in the workspace above the clone, at most 10 s. No answer: no warning; the existing tool check decides about a missing tool. Major.minor differs from the header's: §2.2. Header missing: nothing to compare, no warning. The pin is read as a file, never through Composer in the checkout: `composer.json` where the build commands run (`Builder::build_subdirectory`; the root for all three), 1 MiB at most, no link followed; anything but text with a version counts as absent.

### 3.8 Builders

`Builder` has, with defaults, so other implementations compile and answer E12: `supports_container`, `container_commands`, `container_artifacts` (P3.1; `core/src/build/plugins/mod.rs`). P7.1 added `private_libraries() -> &'static [PrivateLibrary { package, repo }]` (`repo`: `owner/name`), default none.

`context` must hold `/work/<repo>` and `/work`; the commands run in `/work/<repo>` and take their paths from it.

- **WP Rocket:** the Unix commands on every host. Zip: `/work`, `wp-rocket-<version>.zip`.
- **Imagify:** first a step that removes `generatedpackages/imagify-*.zip` (the scripts of v2.2.9 to v2.3.3 would add to such a zip), then one that takes `roave/security-advisories` out of `require-dev` when `composer.json` names it (`Preparing Composer`; F4, F5), then the official script. Zip: `/work/<repo>/generatedpackages`, `imagify-<version>.zip`. A `composer.json` that Composer refuses fails in that step, with Composer's message. Imagify can thus be built from Windows too: `ensure_platform_supported` is asked only for system builds.
- **BackWPup:** first a step that removes old zips, then one for Composer (`Preparing Composer`, F64), then the system's commands with the plugin's own gulp (F39). Two checks keep the libraries' history out: no `.git` in `vendor` after the install, none of theirs in a zip after gulp. Every step has `COMPOSER_HOME=/work/composer` (§3.11), as the gulp tasks run Composer again, and `COMPOSER_IGNORE_PLATFORM_REQ='ext-*'`: the libraries want `mysqli` and `zip`, which the image lacks and a build does not use. Zips: `/work/<repo>`, one pattern for each variant.
- Hooks (`pre_build_hook`, `build_hook`, `post_build_hook`) are not called: they clean the host's tree or replace shell tools on Windows. CI compares container and host results (P6.1b).

### 3.9 Cache: one mark

A container build is stored under the version `<version>+apvm-container` (`3.24.5+apvm-container`). System builds and all existing entries stay as they are: no schema change, no migration, and apvm does not record which PHP the system used (accepted by the user).

**The whole change** is in `core/src/commands/build.rs`: `stored_version(version, container)` makes the version for every look, lock and write, `shown_version` takes the mark off again for results and the text about a wait. `commands/cache.rs`, `commands/turn.rs` and the `storage` crate know nothing of it. `is_safe_version` refuses a typed or detected version with `+apvm-` in it (`… is reserved`), in upper or lower case, as both are the same folder on macOS and Windows; one that GitHub's file tells before the clone is not looked up. So no system build can read or write a container's entry.

What follows from it: a container build is never answered with a system's zip nor the reverse; equal container builds wait for each other, a system build of the same commit does not; older apvm versions read and clean the same cache. Results and summaries show the plain version; the stored one is seen in the cache's folders only (so in the paths of `cache verify --json`). Tried with the 3.9.0 binary on a cache with both kinds: `info`, `verify`, `gc`, `repair` (its database gone) and `clean` treat them alike. A version over 49 characters is not cached in a container build (a warning, F22). Never stored, as today: untrusted code, `--repo`, `--from-repo`.

**Download caches** (Composer, npm) are not kept: a script could poison them for the next build, they would be the unneeded volumes the request rules out, and they save nothing measurable (F11).

### 3.10 Advice

- **`Advisor`** (`core/src/commands/advisor.rs`), given with `advise(Option<Advisor>)` of `BuildRequest`, `WarmRequest` and `BuildPackageRequest`; default `None`: what Node.js and other library users have, so nothing is asked or told. All clones share one `OnceCell<Presence>`: one look per command, at most 1 s; slow, hung, broken or without permission is `Silent`. The look asks an engine in two rounds, `--version` with the context, then `ps` with `version`: four programs one after the other were too slow where each needs 0.27 s. `Engine::find` has 10 s and still asks one by one. `recommend(project, engine)`, or `warn_only()` where no advice may be given ("No advice" in §2.2): then no engine is asked. `knowing(presence)` for tests.
- **`BuildEvent::SystemBuild { php, untrusted, windows_way, presence }`** right before the first command (`tell_system` in `checked_out.rs`): if the PHP differs, the code is untrusted or a container can be recommended. An engine is asked only if one of the three is a reason: untrusted, Windows and a plugin with a way of its own there (`Builder::has_windows_way`), or `PhpDiffers::container`, the PHP a container would have if that helps (`None` after T1b, for the same PHP, for none).
- **The CLI's `commands/build/advice.rs`** has all sentences: the pure `notes(plugin, system, is_advised)` for T1–T4 and T15, `on_refusal(error, advisor)` for T4 at a question or a refusal and T14. `windows_way` is a field of the event, so every system tests both. T4's sentence about private libraries and T7 share `private_libraries`. `BuildContainerArgs::advisor` decides which `Advisor` it is, once for all attempts.
- **`run_approved`** gets it in `Terms`, and awaits `on_refusal` before the question. The question, its answers and the default (`N`) stay; the advice says `add --container`, so the approval is always for exactly the run that was asked about. After a refusal the line is part of the failure (`Advised`, in `BuildFailure` and `Failure`): shown after the message, in JSON a notice beside it.

### 3.11 Private libraries (BackWPup)

Approved by the user for trusted code; for untrusted code a decision of the supervisor after the user's "as long as they can be correctly built": it gets them too, and is told so (T7, T8).

- **When:** in `build_checked_out`, container builds only, so always after the approval, never for a cache hit.
- **What:** the builder's fixed list, never `composer.json`: code could name any private repository there. Trusted code: all branches and tags; untrusted code: the default branch and tags only. Never `refs/pull`. With history (F7).
- **How** (`core/src/git/private.rs`): a bare repository made by hand in the workspace; `git ls-remote --symref` gives the default branch and what there is, then `git fetch --stdin` gets those commits with their history, the token as for a clone (`git/auth.rs`). By commit and not by name, as macOS and Windows take branches like `Fix/a` and `fix/b` for one; so apvm itself writes `packed-refs` and `HEAD`. git works in a repository of its own, from which only the packs are moved: with some settings of a user (`fetch.pruneTags`) it also writes tags and a reflog with their name. So no hook, template, alternates, address, token or path can be in the copy. One repository after the other, all within one step limit.
- **In the container** (`core/src/build/container/libraries.rs`), beside the sources in their tar: `/work/private/<name>.git`; `/work/home/.gitconfig` with `insteadOf` for its `git@github.com:`, `ssh://git@github.com/` and `https://github.com/` addresses that end in `.git`, as Composer makes them for each `vcs` repository. `/work/composer/cache/files/<package>/<SHA-1 of the address>.zip`: the archive of each commit that `composer.lock` names (`libraries/archives.rs`, `git archive` on the host without the user's settings). Composer looks there before it asks GitHub, so with `COMPOSER_HOME=/work/composer` it installs what it does on a system with a token: no history, no `export-ignore` files, the same `installed.json`. A commit that is on no branch or tag of the copy ends the build and is named. The copies stay for the gulp tasks, whose Composer looks for versions again (F64); nothing is to be cloned from them, as a clone brings the history into the zip.
- **`composer.lock` is checked first**, before an engine is asked: a regular file with a list of packages, and for each of the libraries in it, once, GitHub's archive as `dist` without a checksum. Else `Error::Build` names the file or the library: Composer 2.11.4 answers a missing archive with GitHub's 404 and does not clone instead; without `dist` it clones. All 54 versions published from 4.1.1 on have such archives (their `installed.json`).
- **Order:** with private libraries the engine is looked for first, then they are fetched and packed with the sources, then the image. So E1–E4, E10 and E12 come before any fetch; E13 cannot (only a container tells its mounts), but nothing was copied in then.
- **GitHub, seen anonymously:** it gives commits by their name with one more question (30 branches and tags in 1 s), and answers git for a renamed repository without a redirect. Not seen: its words for a token that is valid but may not read the repository.
- **When it fails** (`Error::Build`): no token, or GitHub refuses it (wrong, expired, no access, single sign-on): `<plugin> needs the private repository <repo>, which apvm's GitHub token cannot read: use a token that can`, then git's words. Anything else (GitHub not reachable, a redirect, git older than 2.31), where another token would not help: `…, which could not be fetched: <git's words>`.

## 4. Decisions

| # | Decision | Reason, alternatives in one line |
|---|---|---|
| D1 | Nothing of the host is mounted, the cache neither | A mount is writable by the scripts or shows other builds; VMs, remote engines and SELinux do not share every folder; file owners differ. Cost: under 1 s |
| D2 | **The question about untrusted code stays**, with a true text (T6) | The container protects this machine's files, not its network, nor the site that gets the zip |
| D3 | `wp …` commands, git and the clone stay on the host; `wp install`'s build can use a container | They need SSH keys, the agent and `known_hosts`, and run no foreign code here |
| D4 | No compose | One container, no services. Podman and Colima users often lack it |
| D5 | Exec per step instead of one script | Labels, limits, stderr and exit code per command stay as they are |
| D6 | No firewall in this version | The user's decision; designed and tested in [container-firewall](container-firewall.md). Until then the texts say what is reachable |
| D7 | The internet stays open | npm, Composer and Strauss need it. So sources can be sent away: hence the short `.git` |
| D8 | `--container`/`--no-container`, config `container`; no environment variable | Like `--no-cache`, `--no-license`. A variable reaches every script silently |
| D9 | Always the lowest PHP the plugin supports | The user's decision; choosing it is the follow-up plan |
| D10 | Own crate | Testable alone with a fake engine, as `apvm-process` and `apvm-sites` |
| D11 | Private libraries: fixed list, fetched by the host after the approval, for untrusted code too, with fewer branches (§3.11) | Without them such code cannot be built; the question and the warning tell it. Rejected: names from `composer.json` (any private repository), one commit without history (F7) |
| D12 | The image is not published, no Dockerfile | The request: only the files. Scripts instead of a Dockerfile: F30 |
| D13 | An older apvm's `config set` can drop `container` (F23), which switches the isolation off: accepted | Told in the README; the `Container:` line shows how each zip was built |
| D14 | The mark has no number | A changed recipe does not make old zips wrong, as an updated system PHP does not today. If ever needed: `+apvm-container2` |
| D15 | The advice names an option; no third answer at the question | Safe and small: the approval stays about one kind of run. Costs one repeated command |
| D16 | The cost of the image is told, not asked | Asked for with `--container` or the config; a question would stop scripts |
| D17 | Imagify is built without its development package `roave/security-advisories` (F4, F5) | Else not with its lowest PHP. The user was told |
| D18 | One retry instead of a lock between two makers (F43) | A lock needs a place both agree on, and does not work with a remote engine |
| D19 | `container-engine` / `containerEngine` stays | Who has both engines may want the rootless one; CI needs it to test Podman beside Docker |

## 5. Risks

| Risk | Mitigation |
|---|---|
| Existing builds change | Every new branch depends on a request for a container or an `Advisor`; the runner's and the cache's existing tests stay unedited (P3.3, P4.1); JSON only gains fields |
| Users take the container for full protection | T4, T6, T12, T13 and the docs name what is reachable; the question stays (D2); the firewall is planned |
| Private libraries leave with untrusted code | Only after an approval that says so; fixed list; no pull requests or other branches; the token stays outside |
| The PHP warning annoys who always builds with a newer PHP | Wanted by the user; one line per build, never a stop |
| A hole in the engine or kernel lets a script out | Not ours to close: no capabilities, seccomp, other user, rootless engines recommended in the docs. The question stays (D2) |
| Docker Hub, Alpine or getcomposer unreachable or limited; a pinned digest disappears | Two pulls, once; E5 names the reason and the hosts; weekly CI (P6.1b) |
| Upstream changes a build script and needs a tool the image lacks | The step fails with its stderr; new image with the next release |
| Company TLS inspection: the image or a step's download fails | E5's certificate case; documented: build on the system |
| Podman/Docker word their errors anew | Texts only choose the advice; `<detail>` is always shown; the retry (F43) reads no text |
| Told sizes become untrue | One table, checked by CI against `du` |

## 6. Phases

Stack: Rust 1.97, tokio 1, clap 4, napi 3; new: `tar` 0.4.47; `sha2` 0.11 and `rustix` 1.1.6 are in the workspace. Image: Alpine 3.23, Node 24 LTS, Composer 2.11.4, PHP 7.4 and 8.0–8.5. **Every phase:** AGENTS.md's validation suite; unit tests for each function; **README, skill and AGENTS.md lists in the same change as the commands, options, notices or JSON they describe**, samples in `cli/tests/cli_json/`. "Fake engine": a shell script `tests/support/fake-engine` that records its arguments and answers from files (Unix), like `tests/support/fake-remote`; `FORBIDDEN=1` makes every call fail the test. **Tests with a real engine** are `#[ignore]`d, need `APVM_E2E_CONTAINER=docker|podman` and a throwaway machine, and run in CI or the lab only, never with the engine of a development machine.

Order, at most three workers:

| Step | At the same time |
|---|---|
| 1 | P1.1, P1.2 (done), P1.3 (in audit) |
| 2 | P2.1, P3.1, P3.2 |
| 3 | P2.2, P2.3 |
| 4 | P2.4, P3.3 |
| 5 | P4.1 (P2.4 may still run) |
| 6 | P4.2 |
| 7 | P5.1, P5.4, P7.1 |
| 8 | P5.2, P5.5 |
| 9 | P5.3 (P5.5 may still run) |
| 10 | P6.1b (P6.1a is done), P7.2 |
| 11 | P8.1 |

**Shared files.** The owner merges first; the other takes develop in and adds its lines.

| Step | File | Owner |
|---|---|---|
| 2 | root `Cargo.toml`, `Cargo.lock` | P3.2 (`tar`); P2.1 takes only crates of the workspace into `container/Cargo.toml` (its lines in `Cargo.lock`: `cargo check` after the merge) |
| 2 | `core/Cargo.toml` | P3.1 (`apvm-container`); P3.2 adds `tar` |
| 2 | `core/src/build/mod.rs` | P3.2; P3.1 does not touch it |
| 3 | `container/Cargo.toml`, `Cargo.lock` | P2.2; P2.3 needs no new dependency. `container/src/lib.rs` is finished by P2.1 |
| 4 | AGENTS.md, skill, `cli/README.md` | P2.4; P3.3 has nothing for users |
| 7 | AGENTS.md, skill, `cli/README.md`, `core/README.md` | P5.1; P5.4 writes only `napi/README.md`, P7.1 only code comments |
| 7 | `napi/src/types.rs` | P5.4 |
| 8 | – | P5.2 only CLI, P5.5 only napi |
| 10 | – | P6.1b only `.github/`, `tests/`; P7.2 the rest |

### P1.1 — `apvm-process`: bounded output, input from a file · S · medium · Depends: – · ∥ P1.2, P1.3
- `process/src/lib.rs` (new code in `process/src/captured.rs`): `output_tail(command, most)` keeps the last `most` bytes per stream while reading all; `feed(command, input: std::fs::File)` streams it to stdin and closes it (a broken pipe is no error: the exit status tells); `save(command, to: std::fs::File, most)` writes stdout to `to`, and past `most` kills the tree and returns `FileTooLarge`.
- `BuildRunner::run` uses `output_tail` with 4 MiB (its `BuildOutput.stdout` may then be cut: note it in its doc).
- Tests: exact boundary, one byte more, both streams full at once (no deadlock), child that never reads, dropped future kills the tree.
- Done: existing tests of `process` and `runner.rs` unchanged and green.

### P1.2 — Crate `container`: PHP versions, "inside a container?" · S · easy · Depends: – · ∥ P1.1, P1.3
- New `container/{Cargo.toml,src/lib.rs,src/php.rs,src/inside.rs}`, root `Cargo.toml`, dependency-guard test as in `apvm-process`, AGENTS.md (crate). `Php` with the digest table; `at_least(major, minor)`; §3.6 as `Facts::read()` and pure `Facts::inside()`.
- Tests: each sign of §3.6, alone and with what it needs; the mountinfo lines of an OrbStack machine, Docker, rootless Docker, Podman, BuildKit (F16) and a WSL distribution with `/.dockerenv`; `at_least` of 5.6, 7.2, 7.4, 8.0, 8.5, 8.6.
- Done: `inside_container()` is false on this machine and on CI runners, true in `docker run`.

### P1.3 — Warning about the system's PHP · done, in audit · ∥ P1.1, P1.2
- What later phases build on: `core/src/build/php.rs` (`PhpVersion`, `PhpDiffers::between(used, lowest, pinned)`, `lowest_php`, `pinned_php`), `BuildRunner::used_php()`, `Builder::main_file`; `tell_system` in `core/src/commands/checked_out.rs` reports `BuildEvent::SystemBuild` (§3.10); the CLI's sentences are in `commands/build/advice.rs` (text, `php_differs`, run log); napi's `JsBuildEvent::of` drops the event. Test stand-ins for `composer` and `php`: `core/src/build/stand_ins.rs`, `use_other_php` in `cli/tests/cli_json/build.rs`.

### P2.1 — Finding an engine, holding a container · done · ∥ P3.1, P3.2
§3.2 has what it offers, the code's documentation the rest. For later phases:
- **Every text of §2.4 is in `container/src/error.rs`** (E5's line for a full disk: `Free some space (<engine> system df shows what uses it)`), with `reason()`, `code()` and `engine()`. What others say goes in as `Shown`, which escapes it: `<step>`, `<plugin>`, `<path>`, `<why>` too. `output()` is for what a step printed (§2.4).
- `image.rs` and `run.rs` are declared and empty.
- **Fake engine:** `tests/support/fake-engine` tells how it works; in Rust `apvm_container::test_support::FakeEngine` (feature `test-support`).
- **Real engine:** `container/tests/engine_e2e.rs`, in CI since P6.1a.
- **Every command given to `Held::start` ends by itself after some time** (F48), as the keeper does at its deadline.

### P2.2 — The image · done · ∥ P2.3
- `container/src/image.rs` with `image/{recipe,cost,space,tidy,calls}.rs` and `image/recipe/*.sh`. For P3.3: `engine.missing(php)` gives the `Cost` to tell (its `Display` is the middle of T10, from `about` to `kept`), then `engine.image(php)` checks the space (E8) and makes what is missing, and before the container starts `engine.remove_old_images()`.
- Causes of a failure (`cause_of`, first match): disk, certificate, network; Docker Hub's limit (`is_limited`) only for a `pull`. `ca-certificates` in a list of packages is no certificate problem, digits of a digest are no `429`.
- Pins are in `php.rs`, `image/recipe.rs` (Alpine) and `image/recipe/base.sh` (Composer, its checksum); any change of them makes new images.
- Real engine: `container/tests/image_e2e.rs`, in CI since P6.1a; with `APVM_E2E_SECRET` it checks that nothing of the engine's settings gets into an image.

### P2.3 — The container · done · ∥ P2.2
§3.2 has what it offers, §3.4 the reasons. For later phases:
- `start` takes the image's name (`image.name()`). **Pack the sources before it:** `put` must come within `Limits::idle` (10 minutes), and makes `/work/home` and `/work/tmp`.
- After each step that is not `Ended::Done` ask `failure(label, ended)` first (up to 3 s); `None`: the step's own stderr is the reason. After a step that was stopped (step limit), only `finish` or drop.
- `put` that fails without the container's end is E6 (`the sources could not be copied in: …`); `find` and `get` give E11; cut off, E7.
- **Order of calls of an engine in `start`:** `ps`, on Docker `volume ls`, `run`, on Docker `info` (F73), on Podman one `exec` that prints the mounts and limits (a fake Podman has to answer it: `run/fixtures/`). `FakeEngine::work_remotely` makes it a remote one before 5.0, which refuses what that does not have and changes the filters of `image ls` (F69). Every `exec` has `setpriv --seccomp-filter <file>` and the shell of `run/ended.rs` before its program: a fake `exec` has to end with 113 when all went well.
- Real engine: `container/tests/run_e2e.rs`, with the image for PHP 7.4; in CI since P6.1a. It needs an engine without other containers.

### P2.4 — `apvm container` · done · ∥ P3.3, P4.1
- `container/src/upkeep.rs` (`status`, `clean`), reached as `apvm_core::{container_status, clean_containers, engine_with_images}` (the last for `uninstall`: one question, 5 s at most), which keep the credentials out of the engine (P5.5 too). `cli/src/commands/container{.rs,/json.rs}`; `references/json.md` has the documents, README and skill the rest.
- **What is apvm's is decided in one place:** `clean` uses `Engine::remove_leftovers`, `tidy::tidy` and `tidy::remove_named` (also the old images' clean-up); `upkeep.rs` (`upkeep/images.rs` asks for the images, `upkeep/report.rs` is what is told) only decides what must stay: what any container uses, with its base; every base and young image while an `apvm-image-…` container runs; a base alone or an image without a name under 10 minutes old (its PHP is being downloaded, which nothing shows).
- **Not seen:** a build between finding its image and starting its container, or one that downloads the PHP for an old base. It fails and works when run again.
- **Seven questions for `status`, about three more for a plan:** a remote engine may take seconds for each, and all have 30 s. Images are inspected in one call.
- **A remote Podman** is named: §3.2. Not solved: with a connection that needs the SSH agent, `find` fails, as it does not know the address yet and takes the agent away.
- **What the engine does not remove** is in `kept`, a volume too: one that got a container meanwhile is not listed as lost any more, but the engine's refusal names it.
- Sizes: each image without the one it stands on, by their layers; `shared` if an image of the user's with apvm's label has all of its layers. `status` lists downloads of an interrupted making and images without a name too.
- **One engine is looked at,** the one builds would use; the other one is named if it is installed, with why it cannot be used if it was asked (`other_problem`). For the other: `container-engine`.
- **Tests:** the CLI's `Sandbox` puts a `docker` and a `podman` that fail before the system's and points `DOCKER_HOST`, `CONTAINER_HOST` and `CONTAINERS_CONF` nowhere (F62), as `__tests__/setup.ts` does for vitest; `cli/tests/common/engine.rs` and `FakeEngine::store` are an engine with images. Real engine: `container/tests/upkeep_e2e.rs`, two downloads, in CI.

### P3.1 — Builders · done · ∥ P2.1, P3.2
- §3.8; `apvm_core::container` is the crate `apvm-container`. For P3.3: `ContainerArtifact { variant_id, dir, glob }`, `dir` absolute in the container; the zip keeps its name. Run with these commands in the lab (Podman, PHP 7.4): both plugins build, platform check 70400. Imagify's script is `export-ignore`: `git archive` would leave it out of the sources.

### P3.2 — Sources as a tar · done
- `pack(checkout, extra: Option<&Path>, workspace) -> Result<File>` (§3.5), the file at its start; the tar's top folder has the checkout's folder name.
- `extra` is packed whole, `.git` included; its files get 0755 or 0644 too, its links stay links (P7.1).
- A submodule's folder arrives without its `.git`. What is neither file, folder nor link, or changes size while it is read, is an error that names it. The workspace must be on the clone's file system, as it is; folders nested deeper than `ulimit -n` (often 1024) are an error.

### P3.3 — Running a build in it · done · ∥ P2.4
- `core/src/build/container.rs` (`InContainer::run`). Order: PHP → sources packed → engine → cost, image → old images removed → container → sources in → steps → zips out → container ends → zips checked. What fails before the engine asks none. When the image is gone at the start (`No such image`, `image not known`: another apvm's `container clean`), image, with its cost, and start are done once more, once only.
- A builder without a container build is E12 here too; E1 is not asked here.
- `BuildEvent::ContainerImage(Cost)` comes before the first download, then a step `Making the container image`. `Cost` names the `engine` too (P5.1), as the text does.
- **Time limits:** packing, making the image, copying in, copying out and checking are steps of their own for the step limit; everything counts for the build limit, also the removal of old images (a minute at most, before the container starts) and the container's end (10 s at most, before the build is told as done).
- Another machine is named, by its context or its address: `(docker at tcp://…, PHP 7.4)`; §3.2.
- Real engine: `core/src/build/container/real_tests.rs` builds both plugins, with `APVM_E2E_SYSTEM=1` also on the system, and prints what differs; for P6.1 too. In the lab with PHP 8.4 on both sides (Docker rootless, Podman): all 1 983 files of WP Rocket equal; Imagify's 887 equal but for the autoloader's class name in three of them (F2, F4). Times with the image there / on the system: Imagify 40 to 86 s / 38 to 44 s; WP Rocket with the image made first 30 to 35 s / 5 to 15 s. With PHP 7.4 both ask for 7.4 (`platform_check.php`), also with the filter and image that came with P2.3's audit: WP Rocket 25 to 32 s, Imagify 116 s on a busy machine. One of three Imagify builds failed there with `No space left on device` from the step while the disk had 17 GB free: the lab's own limit (F61), nothing of apvm's.

### P4.1 — Requests, with the cache mark · done · ∥ P2.4
- `core/src/commands/container.rs` has the API for front ends: `ContainerRequest`, `ContainerOrigin` (`engine` is a `Kind`), `Placement::choose`, `may_download_release`; `.container(…)` on `BuildRequest`, `WarmRequest`, `BuildPackageRequest`. Tests of whole builds: `core/src/commands/build/container_tests.rs`, where the two kinds leave different files.
- E1 and E12 come first in `produce_plain`, so also for a cached build. They say `untrusted: true`, as nobody knows yet whose code it is. **Not for a release (§2.1):** what may be a download (`may_download_release`) is checked again once the lookup found no release, before anything else is fetched. `BuildPackageRequest::check_possible` is the check for front ends with work before the build; it lets a bare version through, so for one without a release the refusal comes from the build: after the plan and its confirmation, before any site is changed.
- The platform (`ensure_platform_supported`) is checked at the same two places since P4.2: a download needs no toolchain either. `check_possible` asks for it too, so `wp install` and `installBuild` refuse before any site is contacted. apvm downloads no releases of Imagify, the only one refused on Windows (`has_releases: false`; few have a zip), so the free download is the rule for later plugins; its `release:…` there says where the advised `tag:…` can be built. Tests on every system: `core/src/commands/build/platform_tests.rs`.
- `BuildOutput.container`: `Some` with both `None` from the cache; `None` for a release. Of a partly cached build it tells about the variants built now.

### P4.2 — Untrusted code · done · ∥ –
- `in_container` of `ForkNotApproved`, `LocalRepoNotTrusted`, `SourceRepoNotTrusted` chooses the text (T12). The gates in `core/src/commands/trust.rs` know no container: who calls them adds `Error::for_build_in`. T6, T13 are P5.1's.
- **E13:** `InContainer::copy_in` is the only way sources get into a container and refuses first, by `untrusted` (`strip_credentials`), which no approval changes. The image is made before that: only a container tells its mounts.
- An approved fork PR may still be answered from the cache with what a trusted build of the same commit left there, as on the system.
- Tests: `core/src/commands/build/container_trust_tests.rs`, with a fake Podman whose mounts are in the file `mounts` (`working_engine`).

### P5.1 — `apvm build` and the config keys · done · ∥ P5.4, P7.1
- `cli/src/commands/build/container.rs`: `BuildContainerArgs` with `place(settings, inside_container) -> Placed { request, is_nested }`; `tell(event, is_nested, told, show)` for T9 and T10, `advice(error)` for the `--no-container` line and the commands of `engine_advice`, `summary_line`, which `build_summary` has. `cli/src/commands/container/settings.rs`: `ContainerSettings` of the config file; `load_settings` in `main.rs` gives it.
- **T9** comes with `BuildEvent::ReferenceResolved`, if that is no release: the first moment that nobody can download one any more, and once, as a retry does not show that event.
- **The questions** take `in_container` from the core's refusal, so T6 needs nothing in `run_approved`.
- **`container-engine` is kept as text:** an engine that only a newer apvm knows stops `apvm container`, and a build once it needs an engine (E16, `ContainerRequest::unknown_engine`). The error does not repeat it.
- **Tests:** `cli/tests/cli_container_build.rs`, whole builds with `FakeEngine::builds()` (`container/src/test_support.rs`), whose steps run on this machine. The core has scripts like it of its own (`build/container/tests.rs`, `working_engine`), which could use this one. What needs GitHub's answers (`--from-repo`, a fork's PR, a bare version) is tested in core and by unit tests of `tell` and the questions; so is `inside a container`.

### P5.2 — `apvm wp install` · done · ∥ P5.5
- `InstallArgs` flattens `BuildContainerArgs` with a help of its own. `InstallArgs::placed` decides before the plan, as the plan shows it, so the config file is read there (`BuildContext::containers`; not for zips alone). One that is unreadable stops no plan, as before, but always the build (`ApvmPackager::placed` keeps why), even if it can be read by then: it is warned about before the plan (`ApvmPackager::config_warning`; why only on stderr, as it may quote a secret), and `InContainer::Unknown` says that nobody knows the place. `ApvmPackager::placed` puts it into the request; both reporters of `ApvmPackager::attempt` use `Events::tell`, which calls `advice::tell` and `container::tell`, as `apvm build`'s do.
- **Known before the lookup:** `BuildPackageRequest::container_use(registry)`: `No`, `Yes`, `UnlessRelease` (a bare version of a project with releases: BackWPup's only), for the `Source` line, `source.container` in JSON and `log_line`, which Node.js uses too.
- **What helps after an error** (`container::advice`) is part of `Failure::Core`'s text, after the error as in `apvm build`, not in `failure_advice`, whose lines come before it: "Or use …" needs what it is an alternative to. JSON has it as `hint`, the run log leaves it out.
- **Tests:** `cli/tests/cli_container_install.rs`; `cli/tests/common/placed.rs` has what it shares with `cli_container_build.rs`. T9 as JSON: unit tests of whole runs (`build/json/tests.rs`, `wp/install/build/tests/nested.rs`), as no sample can run in a container. T7 and T8 with BackWPup: `code_of_others_for_backwpup_…` there and the sample `wp-install--container-private-libraries.json`.

### P5.3 — Advice · done · ∥ P5.5
- §3.10; T14's text is in `core/src/build/plugins/imagify.rs`. In Node.js only documentation (`napi/README.md`, "When to use it").
- **`wp install`:** `check_possible` refuses before there is a job, so T14's line has no run log. With `--no-container` the config file is read before the plan too, only to warn: every build needs it.
- **No test asks an engine of this machine:** `BuildSetup::recommend` and `BuildContext::recommend` make the `Advisor`; unit tests put `warn_only` or `knowing` there. The sandbox's stand-ins fail at once, so builds of untrusted code in its tests are told `once docker answers`.
- **Tests:** all combinations as tables in `advice.rs` and `checked_out.rs`; whole runs in `cli_container_build.rs` and `cli_container_install.rs` (one look per command, a hanging engine, `-y`). T14 as JSON: unit tests of whole runs (`build/json/tests.rs`, `wp/install/tests.rs`), as the program can show it on Windows only.

### P5.4 — Node.js: builds · done · ∥ P5.1, P7.1
- `napi/src/container.rs`: `ContainerDefaults::{of, request}` (the instance's defaults, `Placement::choose`), the types `BuildFromOptions`, `JsContainerOrigin`, `JsImageCost`, `JsContainerError`. The last only declares the reasons for TypeScript: a new one in `apvm_container::Error` is added there, in the README and in `container.test.ts` (`is typed`).
- `buildFromPr()` and its siblings have positional arguments, so `container` is in a new last one: `options?: { container? }`.
- `downloadRelease*` asks for the system; `installBuild` relies on `check_possible`.
- `installBuild`'s run log tells of the container since P5.2, by `BuildPackageRequest::log_line`.
- **Tests:** `__tests__/container.test.ts`; its stage, `container-lab.ts`, has the fake engine's answers of `core/src/build/container/tests.rs` once more, as JavaScript cannot use them. What a call asks for is shown there by a Docker that does not run. **Never give a test `createWithTokenResolution()` without a token:** it takes the user's `gh` login, and `backwpup` is then cloned and built. Inside a container: Rust tests with the fact injected.

### P5.5 — Node.js: `containerStatus()`, `cleanContainers()` · done · ∥ P5.2, P5.3
- `napi/src/container_upkeep.rs`: views of `upkeep.rs`'s results with the fields of P2.4's JSON in camel case and its words; a field or reason added there is added here too, with its type and in the README. So that none is missed, `Why`, `Thing` and `apvm_container::Error` are not `non_exhaustive`, and the tests of the napi crate match on them without a wildcard.
- **Tests:** `__tests__/container.test.ts`. The answers of a fake engine with a store are files, `tests/support/fake-engine-store/`, which `FakeEngine::store` and `container-lab.ts` share; those of one that builds are still there twice (P5.4).

### P6.1a — CI: the crate's tests with real engines · done · ∥ all
- `.github/workflows/ci.yml`, job `container` on `ubuntu-24.04` (x64), matrix `docker`, `podman`: `engine_e2e`, `image_e2e`, `run_e2e`, `upkeep_e2e` of `crates/container/tests`. What it does to the runner is in `tests/e2e/container/ci.sh` (its head has the commands), which can be run on any throwaway machine (`APVM_E2E_THROWAWAY=1`).
- **The runner has Docker 28.0.4 and Podman 4.9.3** with crun 1.14.1, rootless. A CI step need not have a login session, so `prepare` starts the user's systemd (`loginctl enable-linger`): without it Podman has no limits. Tried in the lab with Ubuntu 24.04's own packages: nothing had to change for Podman 4.9.
- **Docker Hub (F45):** `image_e2e` makes about 25 downloads, so a registry on the runner, a program and no container, mirrors Docker Hub; each image comes from there once per job. A 429 is waited for twice, then ends the job as `Docker Hub's download limit`, before any test.
- `run_e2e` got `the_filter_alone_forbids_a_user_namespace_and_no_thread`: with Docker's own filter in place nobody saw whose doing it was.
- **After its audit** (with P6.1b): a test that does not run is a failure (`run_tests` in `lib.sh` compares the number that passed with the list; a test that starts itself by name asks first whether there is one; `ci.sh check`: every `*_e2e.rs` has a step). `is_apart` in `run_e2e.rs` looks at the effect of `run`'s options from inside: mounts, `/` read-only, one more seccomp filter than process 1 has, namespaces and interfaces that are not this machine's. The tests themselves want `GITHUB_ACTIONS=true` or `APVM_E2E_THROWAWAY=1`, as they remove images by apvm's label, which an image that a user made of one has too.

### P6.1b — CI: builds, cost, pins · done · ∥ P7.2
- **On every push**, `.github/workflows/ci.yml`, job `container-builds` on `ubuntu-24.04`, matrix `docker`, `podman`; `tests/e2e/container/builds.sh`, whose head says what each command proves. A job of its own, as `container` removes the images again and again and here they are made once: `plugins` (WP Rocket and Imagify at a fixed commit, PHP 7.4), `ci.sh core composer_finds_them` (stand-ins for BackWPup's libraries: its repository is private and CI has no access), `compare` (F2: `diff -r` of WP Rocket built by the runner and in a container, both with the runner's PHP and the image's Composer), `hostile` (the plugin in `hostile/`), `killed`, `disk 2`, `clean`.
- **Weekly (Monday) and by hand**, `.github/workflows/container-pins.yml`; by hand before a release:
  - `measure` (`pins.sh`): every PHP on x64 and arm64, download, peak and lasting use, not above the table of `image/cost.rs` and not below half of it; with Docker's containerd store, which needs most. 2 MB of a download are not counted, as all that the runner receives is.
  - `disk`: 12 builds of Imagify in a row (F61), and `real_tests.rs`, which builds what upstream has today.
  - `macos`, `windows`: the commands of `builds.sh`, on macOS also `run_e2e`.
  - `tell`, only on `develop` and the only job that may write, and only issues: one names the jobs that failed (`measure`, `disk`, `macos`, `windows`), one the newer pins; both are kept up to date and closed by themselves (`tests/support/issue.sh`, shared with `qa-pins.yml`), and only issues that GitHub Actions opened are touched. So a red weekly run reaches everyone who watches the repository's issues. It has run only with stand-ins so far (`self-test.sh`).
- **What is proven where** (GitHub, 2026-12-28, rounds 3 to 6; the last one with `6ecb1c3`; each plugin at a fixed commit):

  | Machine, engine | Both plugins | `hostile`, `killed` | `run_e2e` | `compare` with the system | Seconds: WP Rocket with the image / Imagify |
  |---|---|---|---|---|---|
  | Linux x64, Docker 28.0 | yes | yes | yes | PHP 8.3, all 1 568 files | 23–50 / 29–56 |
  | Linux x64, Podman 4.9 | yes | yes | yes | the same, but see "proxy" | 24–47 / 29–50 |
  | macOS Intel, Colima, Docker 29.5 | yes | yes | yes | PHP 8.5, all 1 568 files | 195–275 / 341–532 |
  | macOS Intel, Podman machine 5.8 (SELinux) | yes | yes | yes | the same | 164–211 / 391–508 |
  | Windows, WSL 2, Podman machine 5.8 | yes, T16 told | yes | not made for Windows | PHP 8.5, the names of the 1 568 files | 59–74 / 63–96 |
  | Windows, WSL 2, Docker 29.1 | yes | yes | not made for Windows | PHP 8.5, the names of the 1 568 files | 53–56 / 61–79 |

  Measured against the table: download 84 to 96 %, peak 82 to 93 %, kept 85 to 97 %.
- **A command that is cut off** (F74): `builds.sh relayed` on Windows, over its own relay from `127.0.0.1`: apvm says so with and without the image, and delivers nothing. If Microsoft repairs the relay, that is a warning in the run, and the step can go. A step cut off after the sources went in: `run_e2e`, `a_step_that_a_relay_cuts_off_does_not_count_as_done`, with a relay of its own.
- **A check that cannot fail proves nothing,** so: an engine that does not answer is a failure, not "nothing left"; `hostile/try.sh` begins with an attempt that must work and ends with a last word; `compare` looks where each build ran; both zips have a least number of files. `self-test.sh` tests that, without an engine, as part of job `container`.
- **By chance:** both plugins get libraries without a lock file from Packagist, npm and GitHub, also at a fixed commit. So `builds.sh` builds once more after two minutes, with a warning in the run, if the message is one of a failed download (then the log also has how that host looks from the runner and from a container), and `compare` compares once more, as a library may be released between its two builds. Everything else fails at once. The commit is given whole: apvm goes on without GitHub's API when that has its limit.
- **A proxy of the runner:** some of GitHub's runners send `api.github.com` to a proxy of their own at `127.0.0.2`: their `/etc/resolv.conf` ("Written by repoint-resolv-conf, which forwards through the egress proxy while it is healthy") names a resolver at `127.0.0.100`. A rootless Podman's containers ask that resolver through Podman's own (`10.0.2.3`), look for the proxy in themselves and are refused at once; they also have Azure's resolver, and the faster answer counts, so it comes and goes. Docker leaves resolvers on loopback out, so its containers are not affected. Seen in `compare` in round 6 and, by the same message without the addresses, in round 3. No way around that proxy is taken, as what it is for is not known. Instead `builds.sh` measures it (`unreachable_host`: only Podman, Composer ended by refused connections to one host alone, that host a loopback address on the runner and in the container) and then ends the command with the warning `Not tested on this runner`; anything else stays red. On a push this then still proves: the same commands with Docker, among them `compare`; Podman's `run_e2e`, `image_e2e`, `engine_e2e`, `upkeep_e2e` and `hostile`, `killed`, `clean`. If `plugins` ended so too: not that Podman builds the real plugins. `real_tests.rs`, weekly, does not know the case and would be red. Tried in the lab with such a resolver.
- **macOS** (asked for by the user): GitHub's arm64 Macs cannot run a VM within theirs (GitHub's documentation, "Limitations for arm64 macOS runners"), the Intel ones can: `macos-15-intel`, engines installed by `macos.sh` from fixed versions with checksums. Podman 6 has no program for Intel Macs: 5.8. A run takes 35 to 45 minutes, most of it the slow machine, so not on every push. It found that a remote Podman has no `--env-host` (F66) and F72.
- **Windows:** WSL 2 on `windows-2025` (`windows.sh`), with a Podman machine and with Docker in Ubuntu. Docker is asked at the distribution's own address, as Windows' relay from `127.0.0.1` cuts commands off; a rule keeps the containers away from it (`iptables`, tried in the lab, not yet on Windows). On Windows `compare` needs extensions that the runner's PHP leaves out (`fileinfo`, `sodium`), and only the names of the files count: Composer writes some files in another way there. It found F73, F74 and a crash of the CLI for its small stack. Once a runner was lost while Ubuntu was installed: that is GitHub's; run it again.

### P7.1 — Private libraries · done · ∥ P5.1, P5.4
- §3.11, T8. BackWPup is the one plugin with a list (P7.2). The step that is reported and that the limit names: `Fetching the private libraries`.
- T8's text is in `core/src/build/container.rs` (`gets_libraries_text`).
- Tests with a stand-in for github.com, a `git` first on `PATH` that sends the real one to local repositories: `core/src/build/container/tests/private_libraries.rs`, whole builds in `core/src/commands/build/container_library_tests.rs`. With Composer itself (`composer_finds_them_in_a_real_container`, ignored): in the lab on Docker 29 and Podman 5.4 with PHP 7.4: `composer.lock` installed from the archives (so a Composer that names its cache files differently is seen), another branch found (trusted code only).

### P7.2 — BackWPup · done · ∥ P6.1b
- Builder and commands: §3.8; archives in Composer's cache: §3.11 (`core/src/build/container/libraries/archives.rs`, new dependency `sha1`); why Composer asks git there: F64. T7: `gets_libraries` in `cli/src/commands/build/approval.rs`, which finds the plugin by its repository, so the questions of `apvm build` and `wp install` need nothing. A question has no JSON form; what it tells is T8's notice of kind `build` (sample `build--container-private-libraries.json`).
- **Compared:** version 5.7.10, `free`, `pro-de`, `pro-en`, PHP 7.4.33 and Composer 2.11.4 on both sides, Docker 29, arm64; on the system with GitHub's own archives and Node 26 instead of 24. All 5 217 (free) and 5 531 (pro) entries have the same names, modes and content but one, `languages/backwpup.pot`: its `POT-Creation-Date`. `free` also equals the published plugin but for that date, `readme.md` (published as `readme.txt`), the store's `.htaccess`, and 33 entries' executable bit. `git@github.com:` addresses of the private libraries are in `installed.json` of all of them. All three variants take about 3 minutes. **Again on `868302f`,** without `preferred-install: source` and with the check of `composer.lock`: 5.7.10, all variants, on Docker and Podman, and develop's head on Docker: equal but for that date.
- **On the system** BackWPup needs a GitHub token in Composer's own configuration, or archives in its cache; in a container only apvm's.
- `master` is the default branch of `backwpup-shared`.
- **Versions before 4.1.1** also need `inpsyde/plugin-environment-checker`, which is not public (3.7.0 and older: Bitbucket): no container build. Inferred from the published `installed.json`, not built.
- E12 is left for builders of others; its tests use stand-ins. P5.3: its advice (T3, T4) counts for BackWPup too.

### P8.1 — Release 3.10.0 · S · easy · Depends: all · ∥ –
- Start the workflow `Container pins` by hand on `develop` after the merge of P6.1b: the first real run of `tell`, and of what came after the last round (`windows.sh`'s rule, the limits of the steps).
- Read README, skill and `--help` once as a whole: what is and is not protected (§3.4), engines tested, disk use, the limits. Bump pins (digests, Composer) and run that workflow on the result, skill check against the binary, usual release steps. Try once by hand: Docker Desktop or OrbStack on macOS, Windows with Docker Desktop if at hand. Add "bump the container pins" to the release checklist. Clear this plan as the other released ones. Publishing needs the user's word.

## 7. Later, not in this plan

- The firewall: [container-firewall](container-firewall.md). Prepared here: process 1 is a script of apvm's, root, and says `ready` before anything runs; error reasons can grow; what is reachable is said in one place (§2.2, §3.4).
- Choosing the PHP: [container-php-choice](container-php-choice.md). Prepared here: every version with `+apvm-` is reserved and the plain mark means "lowest PHP"; `build.container.php` may be `null`; `ContainerRequest` can grow; image tags name the PHP.
- The PHP difference as plain data for Node.js.
- Tell at `wp install` that a zip's `platform_check.php` needs a newer PHP than the site has: catches F1 for system builds and every `--zip`.
- A third answer at the question that switches the build to a container (D15).
- `public.ecr.aws/docker/library` as a second source when Docker Hub refuses (same digests, F45).
- A company's own certificate in the image.

## 8. Lab

OrbStack machine `apvm-docker-lab` (Debian 13, arm64, isolated, limited to 15 GB, which a build can reach: F61; 1.9 GB used, stopped, no secrets, no images). One user at a time: take `~/.cache/apvm-sup/lab.lock` first (common-rules.md). `orb start apvm-docker-lab`, `orb -m apvm-docker-lab bash`; `~/lab/README` explains rootless Docker 29, rootful Docker and Podman 5.4 and each script. `~/lab/v4` is this version: `keeper.sh`, `commit.sh` with the recipe, `size.sh`, `run1.sh` (both plugins on both engines), `race.sh`, `priv3.sh`, `shim/docker`; `~/lab/v3` the one with the firewall. Stop it with `orb stop apvm-docker-lab`, remove it with `orb delete apvm-docker-lab`.

## 9. Not verified

- BackWPup: untrusted code with the real private libraries (with stand-ins it is tested; the default branches and tags hold the commits that today's `composer.lock` names), versions before 5.7.10, the one that was compared (P7.2).
- The look for advice (§3.10) with a remote engine or one that starts when it is asked (systemd's `docker.socket`, OrbStack): it asks whatever `DOCKER_HOST`, the context or `CONTAINER_HOST` names, so it may connect there or wake it.
- A rootful Podman machine, on macOS or WSL 2. On GitHub: what came after round 6 (P8.1).
- Docker Desktop on macOS, macOS on arm64, an engine on another machine, a build with a rootful Podman (failed to start in the lab for a reason of that machine; what its containers have is recorded in virtual machines, F75), Podman before 4.9, a build with a Podman set up by a distribution (Fedora, RHEL), a cloud server's metadata service.
- Windows 11 with Docker Desktop 4.103 (amd64) was tried by hand with 3.10.0-rc.1: both plugins, the cache, a killed build, `container clean`. Not there: Ctrl-C, `wp install`, code of others.
- Under an emulator (`qemu-user`) the filter of §3.4 cannot be loaded: steps fail there. On real amd64 and arm64 it works (CI, lab).
- Colima and the Podman machine: Docker started anew in the middle of a build; that the namespaces are not those of the engine's machine.
- Whether `docker ps` for the advice wakes a sleeping OrbStack or Desktop; the 1 s limit holds either way.
- The told cost with engines other than Docker 29 (both stores), 28 (containerd store) and Podman 5.4.
- A remote Podman's program before 4.4 (from the source: 4.0.0 and 4.0.3 are alike), a service other than 5.4, and one behind a slow line.
- E3's text for a stopped Podman machine; engines older than those two; Podman's words for a download limit.

## 10. For the user

1. **To know:** without the firewall a script in the container reaches the internet, the local network and services on this machine. Approved untrusted BackWPup code also gets the three private libraries. An older apvm's `config set` drops `container true` (D13).
