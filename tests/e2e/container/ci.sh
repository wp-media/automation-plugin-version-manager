#!/usr/bin/env bash
#
# ci.sh — run apvm-container's tests with a real engine on a CI runner (job `container` of
# .github/workflows/ci.yml). It changes the machine: Docker's and Podman's settings and
# all of apvm's images. Never run it on a development machine: elsewhere than in GitHub
# Actions it wants APVM_E2E_THROWAWAY=1.
#
# Usage: APVM_E2E_CONTAINER=docker|podman ci.sh COMMAND
#   prepare      Make the engine ready: a session of the user's own for Podman, and a
#                mirror of Docker Hub on this machine that has the images already.
#   test NAME    Run crates/container/tests/NAME.rs (engine_e2e, image_e2e, run_e2e,
#                upkeep_e2e).
#   logs         Print what helps after a failure.
#
# Why a mirror: image_e2e makes its images again and again, about 25 downloads, and
# Docker Hub limits them per network. This way each is downloaded from there once.
#
# Environment: RUNNER_TEMP (the mirror's folder is made in it) and, to try the script,
# APVM_E2E_HUB (https://registry-1.docker.io) and APVM_E2E_PAUSE (60, seconds).
set -euo pipefail
shopt -s inherit_errexit

ROOT="$(CDPATH='' cd -- "$(dirname -- "$0")/../../.." >/dev/null && pwd)"
SOURCES="$ROOT/crates/container/src"
ENGINE="${APVM_E2E_CONTAINER:?is docker or podman}"
STATE="${RUNNER_TEMP:?is a folder for temporary files}/apvm-container"
HUB="${APVM_E2E_HUB:-https://registry-1.docker.io}"
PAUSE="${APVM_E2E_PAUSE:-60}"

MIRROR=127.0.0.1:5000
MIRROR_LOG="$STATE/mirror.log"
MIRROR_VERSION=3.1.5

# usage — prints this file's header comment.
usage() {
	awk 'NR > 2 && /^#/ { sub(/^# ?/, ""); print; next } NR > 2 { exit }' "$0"
}

# fail TITLE TEXT — ends the script with an error that GitHub shows at the top of the run.
fail() {
	echo "::error title=$1::$2" >&2
	exit 1
}

# within SECONDS COMMAND… — repeats COMMAND once a second until it succeeds; fails when
# the time is over.
within() {
	local left=$1
	shift
	until "$@" >/dev/null 2>&1; do
		[ "$left" -gt 0 ] || return 1
		left=$((left - 1))
		sleep 1
	done
}

# use_session — lets this shell's programs find the user's own systemd, whether or
# not they run in a login session, which would say so.
use_session() {
	XDG_RUNTIME_DIR="/run/user/$(id -u)"
	export XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
}

# prepare_podman_session — starts the user's systemd for good. Without it a rootless
# Podman has no control groups, and so no limits of memory and processes.
prepare_podman_session() {
	local groups
	sudo loginctl enable-linger "$(id -un)"
	use_session
	within 30 test -S "$XDG_RUNTIME_DIR/bus" || fail "No user session" "$XDG_RUNTIME_DIR/bus is missing"
	groups=$(podman info --format '{{.Host.CgroupManager}} {{.Host.CgroupControllers}}')
	case "$groups" in
	systemd*memory*pids*) ;;
	*) fail "Podman cannot set limits" "its control groups: $groups" ;;
	esac
}

# images — prints the images the tests need, one per line, as Docker Hub names them: the
# user's Alpine of the tests, and the pins of the sources for PHP 7.4 and 8.4.
images() {
	local alpine php
	echo library/alpine:3.23
	alpine=$(grep -oEm1 'sha256:[0-9a-f]{64}' "$SOURCES/image/recipe.rs") ||
		fail "No pinned Alpine" "none in $SOURCES/image/recipe.rs"
	echo "library/alpine@$alpine"
	for php in V7_4 V8_4; do
		php=$(grep -oE "Self::$php => \"sha256:[0-9a-f]{64}\"" "$SOURCES/php.rs") ||
			fail "No pinned PHP" "none in $SOURCES/php.rs"
		php=${php#*\"}
		echo "library/php@${php%\"}"
	done
}

# mirror_sha256 ARCH — prints the checksum of the registry's archive, from
# https://github.com/distribution/distribution/releases.
mirror_sha256() {
	case "$1" in
	amd64) echo 7f3a513972b879e16d3dda6f95699b71504c953f27516894c76c025472c1808b ;;
	arm64) echo 05ca795bba490ffa4bd263282f208561432d4476c66282ce33f0e74792f4c8d2 ;;
	*) fail "No mirror" "no registry is pinned for $1" ;;
	esac
}

# start_mirror — downloads the registry and starts it as a mirror of Docker Hub: a
# program, not a container, as the tests need an engine without others.
start_mirror() {
	local arch sha256 archive="$STATE/registry.tar.gz"
	arch=$(dpkg --print-architecture)
	sha256=$(mirror_sha256 "$arch")
	curl -fsSL --retry 3 --max-time 120 -o "$archive" \
		"https://github.com/distribution/distribution/releases/download/v$MIRROR_VERSION/registry_${MIRROR_VERSION}_linux_$arch.tar.gz"
	echo "$sha256  $archive" | sha256sum -c -
	tar -xzf "$archive" -C "$STATE" registry
	cat >"$STATE/mirror.yml" <<-YAML
		version: 0.1
		log: {level: warn, accesslog: {disabled: true}}
		storage: {filesystem: {rootdirectory: $STATE/mirror}}
		http: {addr: $MIRROR}
		proxy: {remoteurl: $HUB}
	YAML
	OTEL_TRACES_EXPORTER=none nohup "$STATE/registry" serve "$STATE/mirror.yml" >>"$MIRROR_LOG" 2>&1 </dev/null &
	within 30 curl -fsS "http://$MIRROR/v2/" || {
		cat "$MIRROR_LOG"
		fail "No mirror" "the registry did not start"
	}
}

# is_limited IMAGE — whether Docker Hub refuses IMAGE for too many downloads. Asked
# directly: the mirror says "manifest unknown" for that too.
is_limited() {
	local tls=true said
	[[ "$HUB" == https://* ]] || tls=false
	said=$(skopeo inspect --raw --tls-verify="$tls" "docker://${HUB#*://}/$1" 2>&1 >/dev/null) || true
	echo "Docker Hub: ${said:-no objection}"
	grep -qiE 'toomanyrequests|too many requests' <<<"$said"
}

# fill_mirror — downloads all images through the mirror, each at most three times. A limit
# of Docker Hub is told as such: it says nothing about apvm.
fill_mirror() {
	local image images try
	images=$(images)
	for image in $images; do
		for try in 1 2 3; do
			rm -rf "$STATE/copy"
			skopeo copy -q --src-tls-verify=false "docker://$MIRROR/$image" "dir:$STATE/copy" && break
			[ "$try" = 3 ] || sleep "$PAUSE"
		done
		if [ ! -f "$STATE/copy/manifest.json" ]; then
			! is_limited "$image" ||
				fail "Docker Hub's download limit" "429 for $image: nothing was tested. Run the job again later"
			tail -5 "$MIRROR_LOG"
			fail "Download failed" "$image could not be downloaded from Docker Hub"
		fi
		echo "$image is there"
	done
	rm -rf "$STATE/copy"
}

# use_mirror — makes the engine download from the mirror. The settings that are there are
# kept: the runner's Docker has some.
use_mirror() {
	local settings=/etc/docker/daemon.json
	if [ "$ENGINE" = podman ]; then
		sudo mkdir -p /etc/containers/registries.conf.d
		sudo tee /etc/containers/registries.conf.d/apvm-mirror.conf <<-TOML
			[[registry]]
			location = "docker.io"
			[[registry.mirror]]
			location = "$MIRROR"
			insecure = true
		TOML
		return
	fi
	{ sudo cat "$settings" 2>/dev/null || echo '{}'; } |
		jq --arg mirror "http://$MIRROR" '."registry-mirrors" = [$mirror]' >"$STATE/daemon.json"
	sudo install -m 0644 "$STATE/daemon.json" "$settings"
	sudo systemctl restart docker
	docker info --format '{{json .RegistryConfig.Mirrors}}' | grep -F "$MIRROR"
}

# prepare — see the usage.
prepare() {
	mkdir -p "$STATE"
	"$ENGINE" --version
	[ "$ENGINE" = docker ] || prepare_podman_session
	start_mirror
	fill_mirror
	use_mirror
}

# use_secret — makes the engine give every container a proxy with a made-up password, by
# the engine's own settings. One for FTP, which nothing here uses, so the network stays
# as it is.
use_secret() {
	local proxy
	APVM_E2E_SECRET=$(openssl rand -hex 16)
	proxy="http://apvm:$APVM_E2E_SECRET@proxy.invalid:3128"
	export APVM_E2E_SECRET
	if [ "$ENGINE" = podman ]; then
		# Podman hands on what is in its environment
		export ftp_proxy="$proxy"
		return
	fi
	# A copy, so that a login the runner may have stays
	local settings="$HOME/.docker/config.json"
	mkdir -p "$STATE/docker"
	{ cat "$settings" 2>/dev/null || echo '{}'; } |
		jq --arg proxy "$proxy" '.proxies.default.ftpProxy = $proxy' >"$STATE/docker/config.json"
	export DOCKER_CONFIG="$STATE/docker"
}

# run_test NAME — runs the tests of one file, one after the other: they look at all that
# the engine has.
run_test() {
	case "$1" in
	engine_e2e | upkeep_e2e) ;;
	image_e2e) use_secret ;;
	run_e2e) [ "$ENGINE" = podman ] || export APVM_E2E_RESTART="sudo systemctl restart docker" ;;
	*) fail "No such test" "$1" ;;
	esac
	[ "$ENGINE" = docker ] || use_session
	cd "$ROOT"
	cargo test -p apvm-container --locked --test "$1" -- --ignored --test-threads=1 --nocapture
}

# logs — see the usage. Best effort: each part on its own.
logs() {
	[ "$ENGINE" = docker ] || use_session
	set +e
	uname -a
	"$ENGINE" version
	"$ENGINE" info
	"$ENGINE" ps -a
	"$ENGINE" volume ls
	"$ENGINE" image ls -a
	df -h
	echo "== refused by AppArmor or seccomp, killed for memory"
	sudo dmesg | grep -iE 'apparmor="DENIED"|seccomp|oom' | tail -50
	echo "== the engine's service"
	[ "$ENGINE" = podman ] || sudo journalctl -u docker --no-pager -n 100
	echo "== the mirror"
	tail -50 "$MIRROR_LOG"
}

[ "${GITHUB_ACTIONS:-}" = true ] || [ "${APVM_E2E_THROWAWAY:-}" = 1 ] ||
	fail "Not a throwaway machine" "this changes the machine's engine: see the head of $0"

case "${1:-}" in
prepare) prepare ;;
test) run_test "${2:?is the name of a test}" ;;
logs) logs ;;
*)
	usage
	exit 2
	;;
esac
