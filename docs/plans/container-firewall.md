# A firewall for container builds

Status: **idea, follow-up** of [container-builds](container-builds.md) ("CB"), after it is released; left out of it by the user. The design below was built and tested in the lab on 2026-12-27, against CB's second version. Verify the facts again before planning it in detail. Independent of [container-php-choice](container-php-choice.md).

## TL;DR

- **Goal:** the scripts of a container build reach the public internet only: not the local network, services on this machine, other containers or a cloud server's metadata.
- **How:** process 1 of the container loads an nftables firewall that refuses all that is not allowed, tests it from inside, and only then says `ready`. If it does not hold, nothing runs.
- **Costs:** 3 MB more image, one capability (`NET_ADMIN`) for process 1 only, one new crate (`if-addrs`), and builds that need a package mirror in the local network stop working.
- Always on, no switch: who needs the local network builds on the system.

## Facts (lab, unless a source is named)

| # | Fact |
|---|---|
| W1 | Without it a container reaches the host's `0.0.0.0` ports, other containers, the LAN, on OrbStack and Colima even `127.0.0.1` services, most likely with Docker Desktop and a Podman machine too (CB F14) |
| W2 | The firewall below holds on Docker rootful, Docker rootless, Podman with pasta and with slirp4netns: host ports, `host.docker.internal`, `host.containers.internal`, other containers, 198.18.0.0/15: refused; packagist, npm, GitHub: 200. Also with a default route without gateway, a public gateway, no default route, a name server on the host, a proxy with a password on the host (only its port passes) |
| W3 | IPv6 is refused altogether; held on all three engines in the second audit too |
| W4 | The self-test works: with `nft` replaced by nothing, process 1 ends with `fence open 10.0.0.0` before any step, on all three engines. A UDP write that netfilter refuses fails at once in bash (`>/dev/udp/…`) |
| W5 | A public address of the host (203.0.113.7) is reachable unless process 1 is told the host's own networks; told, it is refused |
| W6 | A step (another user, no capability, `NoNewPrivs`) can neither change the firewall or routes nor signal process 1 |
| W7 | Kernels of Docker Desktop's base (linuxkit 6.6, 6.12) and WSL2 (5.15, 6.6, 6.18) have `NF_TABLES`, `NF_TABLES_INET` (their published configs, not run). **WSL 6.x has `NFT_REJECT_INET` only as a module that is not loaded by itself:** there `reject` fails; `drop` works (tested by the second auditor) |
| W8 | nftables 1.1.5 with its libraries: about 3 MiB more kept |
| W9 | Changing routes instead (first version) failed: a default route without gateway left everything open; addresses outside the listed networks too |

## Design (tested)

Image: `nftables` in `base.sh` of CB §3.3 (new hash, so a new image). `run` of CB §3.4 gets `--cap-add NET_ADMIN` after `--cap-drop ALL`, and a third argument for the keeper. The steps stay user 1000 without capabilities. Process 1:

```bash
# Process 1 of a build container. $1 most seconds, $2 least free KiB in /work, $3 networks of the host (a.b.c.d/n ...)
set -u
no() { echo "fence $*"; exit 5; }
port() { case $1 in https:*) p=443;; *) p=80;; esac; r=${1#*://}; r=${r%%/*}; r=${r##*@}; case $r in *:*) p=${r##*:}; r=${r%:*};; esac; echo "$r $p"; }
allow="" # what the build needs although it may be private: name servers and proxies, on their port only
for ns in $(awk '$1=="nameserver"{sub(/%.*/,"",$2); print $2}' /etc/resolv.conf); do
  case $ns in *:*) f=ip6;; *) f=ip;; esac
  allow="$allow
    $f daddr $ns udp dport 53 accept; $f daddr $ns tcp dport 53 accept;"
done
for u in "${http_proxy:-}" "${https_proxy:-}" "${HTTP_PROXY:-}" "${HTTPS_PROXY:-}"; do
  [ -n "$u" ] || continue
  set -- "$1" "$2" "$3" $(port "$u")
  for a in $(getent ahostsv4 "$4" | awk '{print $1}' | sort -u); do allow="$allow
    ip daddr $a tcp dport $5 accept;"; done
done
gw=$(ip -4 route show default | awk '{for(i=1;i<NF;i++) if($i=="via") print $(i+1)}' | tr '\n' ' ')
closed="0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 168.63.129.16/32 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.168.0.0/16 198.18.0.0/15 224.0.0.0/3 $gw $3"
nft -f - <<N || no "nft"
table inet apvm {
  set closed { type ipv4_addr; flags interval; auto-merge; elements = { $(echo $closed | tr ' ' ',') } }
  chain out {
    type filter hook output priority 0; policy drop;
    oifname "lo" accept;$allow
    ip daddr @closed reject with icmpx admin-prohibited;
    meta nfproto ipv4 accept;
    reject with icmpx admin-prohibited;
  }
}
N
# Its own test, from inside: a packet to each closed network must be refused here.
for n in $closed fd00::1 fe80::1 2001:db8::1 2606:4700:4700::1111; do
  a=${n%/*}; case $a in 0.0.0.0|127.*) continue;; esac
  case $(ip route get "$a" 2>/dev/null) in local*) continue;; esac # the container's own address
  (echo x >"/dev/udp/$a/9") 2>/dev/null && no "open $a"
done
end=$((SECONDS + $1)); echo ready
while :; do
  read -r -t 1 _; rc=$?
  [ $rc -ne 0 ] && [ $rc -le 128 ] && exit 0
  [ $SECONDS -ge $end ] && { echo deadline; exit 3; }
  # free blocks, block size, all inodes (0: the file system has no fixed number), free inodes
  read -r blocks size inodes left <<<"$(stat -f -c '%a %S %c %d' /work)"
  [ $((blocks * size / 1024)) -lt "$2" ] && { echo "disk $((blocks * size / 1024)) KiB"; exit 4; }
  [ "$inodes" -gt 0 ] && [ "$left" -lt 20000 ] && { echo "disk $left inodes"; exit 4; }
done
```

- **Why nftables:** it judges every packet by its destination, whatever the routes are; `nft -f` loads all of it or fails; what is not named is refused. Rejected: routes (W9); an internal network with a proxy container (a second container and a network to clean up, and tools that ignore proxy variables fail); options of pasta or slirp4netns (Podman only).
- **For WSL 6.x (W7):** `drop` instead of both `reject`, or as a second try when `nft` fails. To check then: that the self-test still sees the refusal at once, and that a refused connection does not make a tool wait for its timeout.
- `$3`: this machine's IPv4 networks from its interfaces (crate `if-addrs` 0.16.0, MIT/BSD-3, only `libc`/`windows-sys`): each non-loopback address as its network, or as `/32` if the mask is shorter than `/8`; at most 64, each checked against `^[0-9.]+/[0-9]+$`. Cannot be read: the error below.
- **Exit 5 or no `nft`:** nothing runs. Error `noFence` (`container_failed`): `the container could not be cut off from your local network (<detail>), so nothing was run in it`. A new end reason `NoFence` in `Container::ended`.
- **Texts** (CB §2.2: T4, T6, T12, T13; §3.4 "What it protects"): the network part becomes `away from your files, keys and local network`, with the exceptions below in the docs.

## Known limits, to be said in the docs

- **Stays reachable:** the public internet; the name servers on port 53; a proxy from the engine's own settings on its port, and what that proxy passes on.
- **What apvm cannot know:** company networks with public addresses behind a router or VPN; a remote engine's own public address; under WSL, Windows' public address.
- **VPNs with fake addresses in 198.18.0.0/15** (their DNS answers with them for public names) are shut out: the build then has no internet. Needs a rule or a clear error.
- A network without IPv4 cannot build, as IPv6 is refused.
- Podman's seccomp profile does not block `AF_VSOCK`: sockets to a virtual machine's host pass by netfilter. Block it with a seccomp profile of our own, or say it.
- A package mirror in the local network does not work.
- Not tried: a host booted without IPv6; Docker Desktop and WSL2 themselves.

## Risks

| Risk | Mitigation |
|---|---|
| Builds that work without it stop (mirror, fake-address VPN, odd kernels) | Error with the reason; `--no-container` for trusted code; try it on Docker Desktop and WSL2 before the release |
| It looks closed and is not | Refuse unless allowed; the self-test before `ready`; a CI test with `nft` replaced by nothing |
| `NET_ADMIN` widens the attack surface | Process 1 only, a fixed script of apvm's; the steps have `CapBnd` 0 through `exec --user` and `NoNewPrivs`: assert it |

## Phases

| | What | Effort | Difficulty | Depends |
|---|---|---|---|---|
| P1 | `container/src/networks.rs`: `if-addrs` → pure `networks(&[(ip, mask)])`; tests: loopback, `/32`, `/7`, twice the same, 65 of them | XS | easy | CB |
| P2 | Try the rules on Docker Desktop and WSL2; decide `reject` or `drop`, fake addresses, `AF_VSOCK` | S | medium | CB |
| P3 | `base.sh`, `keeper.sh`, `run` arguments, end reason, error, new costs; with it all texts, README, skill, npm README (else they are untrue). Real-engine tests from the lab's `fence*.sh` | M | hard | P1, P2 |
| P4 | CI: a listener on the host, another container, name server and proxy on the host by port only, `nft` replaced by nothing; release | S | medium | P3 |

P1 ∥ P2. Lab: `~/lab/v3` on `apvm-docker-lab` (CB §8): `keeper.sh`, `fence.sh`, `fence2.sh`, `fence3.sh`, `fence4.sh`, `base.sh` with nftables.
