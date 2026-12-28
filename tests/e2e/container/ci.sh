#!/usr/bin/env bash
#
# ci.sh — run apvm-container's tests with a real engine on a CI runner (job `container` of
# .github/workflows/ci.yml; `container-builds` uses `prepare` and `logs` too). It changes
# the machine for good: Docker's and Podman's settings, all of apvm's images, a mirror that
# goes on running. Nothing puts that back. So never run it on a development machine:
# elsewhere than in GitHub Actions it wants APVM_E2E_THROWAWAY=1.
#
# Usage: APVM_E2E_CONTAINER=docker|podman ci.sh COMMAND
#   prepare PHP…  Make the engine ready: a session of the user's own for Podman, and a
#                 mirror of Docker Hub on this machine that has the images already: Alpine
#                 and these versions of PHP, such as 7.4.
#   test NAME     Run crates/container/tests/NAME.rs.
#   core NAME     Run apvm-core's tests with a real engine that have NAME in theirs, of
#                 crates/core/src/build/container: real_tests (they build what upstream
#                 has now) or composer_finds_them (stand-ins for private libraries).
#   check         Fail if a test of that folder is not run by the workflow.
#   logs          Print what helps after a failure.
#
# Why a mirror: image_e2e makes its images again and again, about 25 downloads, and
# Docker Hub limits them per network. This way each is downloaded from there once.
#
# Environment: RUNNER_TEMP (the mirror's folder is made in it) and, to try the script,
# APVM_E2E_HUB (https://registry-1.docker.io) and APVM_E2E_PAUSE (60, seconds).
set -euo pipefail
shopt -s inherit_errexit

# shellcheck source=tests/e2e/container/lib.sh
. "$(dirname -- "$0")/lib.sh"

HUB="${APVM_E2E_HUB:-https://registry-1.docker.io}"
PAUSE="${APVM_E2E_PAUSE:-60}"

MIRROR=127.0.0.1:5000
MIRROR_LOG="$STATE/mirror.log"
MIRROR_PID="$STATE/mirror.pid"
MIRROR_VERSION=3.1.5

# usage — prints this file's header comment.
usage() {
	awk 'NR > 2 && /^#/ { sub(/^# ?/, ""); print; next } NR > 2 { exit }' "$0"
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

# images PHP… — prints the images the tests need, one per line, as Docker Hub names them:
# the user's Alpine of the tests, and the pins of the sources for these versions of PHP.
images() {
	local alpine php
	echo library/alpine:3.23
	alpine=$(grep -oEm1 'sha256:[0-9a-f]{64}' "$SOURCES/image/recipe.rs") ||
		fail "No pinned Alpine" "none in $SOURCES/image/recipe.rs"
	echo "library/alpine@$alpine"
	for php in "$@"; do
		php=$(grep -oE "Self::V${php/./_} => \"sha256:[0-9a-f]{64}\"" "$SOURCES/php.rs") ||
			fail "No pinned PHP" "none like that in $SOURCES/php.rs"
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

# has_mirror — whether the mirror runs: our own program, not another one at its address.
has_mirror() {
	kill -0 "$(cat "$MIRROR_PID")" && curl -fsS --max-time 5 "http://$MIRROR/v2/"
}

# start_mirror — downloads the registry and starts it as a mirror of Docker Hub: a
# program, not a container, as the tests need an engine without others.
start_mirror() {
	local arch sha256 archive="$STATE/registry.tar.gz"
	arch=$(dpkg --print-architecture)
	sha256=$(mirror_sha256 "$arch")
	! curl -sS --max-time 5 "http://$MIRROR" >/dev/null 2>&1 ||
		fail "No mirror" "something else answers at $MIRROR"
	fetch "https://github.com/distribution/distribution/releases/download/v$MIRROR_VERSION/registry_${MIRROR_VERSION}_linux_$arch.tar.gz" \
		"$sha256" "$archive"
	tar -xzf "$archive" -C "$STATE" registry
	cat >"$STATE/mirror.yml" <<-YAML
		version: 0.1
		log: {level: warn, accesslog: {disabled: true}}
		storage: {filesystem: {rootdirectory: $STATE/mirror}}
		http: {addr: $MIRROR}
		proxy: {remoteurl: $HUB}
	YAML
	OTEL_TRACES_EXPORTER=none nohup "$STATE/registry" serve "$STATE/mirror.yml" >>"$MIRROR_LOG" 2>&1 </dev/null &
	echo $! >"$MIRROR_PID"
	within 30 has_mirror || {
		cat "$MIRROR_LOG"
		fail "No mirror" "the registry did not start"
	}
}

# is_limited IMAGE — whether Docker Hub refuses IMAGE for too many downloads. Asked
# directly: the mirror says "manifest unknown" for that too.
is_limited() {
	local tls=true said
	[[ "$HUB" == https://* ]] || tls=false
	said=$(timeout 60 skopeo inspect --raw --tls-verify="$tls" "docker://${HUB#*://}/$1" 2>&1 >/dev/null) || true
	echo "Docker Hub: ${said:-no objection}"
	grep -qiE 'toomanyrequests|too many requests' <<<"$said"
}

# fill_mirror PHP… — downloads all images through the mirror, each at most three times. A
# limit of Docker Hub is told as such: it says nothing about apvm.
fill_mirror() {
	local image images try
	images=$(images "$@")
	for image in $images; do
		for try in 1 2 3; do
			rm -rf "$STATE/copy"
			timeout 300 skopeo copy -q --src-tls-verify=false "docker://$MIRROR/$image" "dir:$STATE/copy" && break
			[ "$try" != 3 ] || break
			echo "$image: try $try failed, the next one in $PAUSE s"
			sleep "$PAUSE"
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
	# shellcheck disable=SC2016 # $mirror is jq's
	set_docker '."registry-mirrors" = [$mirror]' mirror "http://$MIRROR"
	docker info --format '{{json .RegistryConfig.Mirrors}}' | grep -F "$MIRROR"
}

# prepare PHP… — see the usage.
prepare() {
	[ $# -gt 0 ] || fail "Nothing to prepare" "which versions of PHP? See the usage"
	mkdir -p "$STATE"
	"$ENGINE" --version
	[ "$ENGINE" = docker ] || prepare_podman_session
	start_mirror
	fill_mirror "$@"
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

# run_test NAME — runs the tests of one file.
run_test() {
	[ -f "$ROOT/crates/container/tests/$1.rs" ] || fail "No such test" "$1"
	# Else each download would come from Docker Hub, and its limit look like a fault
	has_mirror >/dev/null || fail "No mirror" "the one of \`prepare\` does not answer"
	case "$1" in
	image_e2e) use_secret ;;
	run_e2e) [ "$ENGINE" = podman ] || export APVM_E2E_RESTART="sudo systemctl restart docker" ;;
	esac
	run_tests -p apvm-container --test "$1"
}

# check — see the usage.
check() {
	local file name
	for file in "$ROOT"/crates/container/tests/*_e2e.rs; do
		name=$(basename "$file" .rs)
		grep -qE "run: tests/e2e/container/ci.sh test $name\$" "$ROOT/.github/workflows/ci.yml" ||
			fail "A test that nobody runs" "$name: no step of ci.yml has it"
	done
}

# logs — see the usage. Best effort: each part on its own, and never a failure. Not every
# job has a mirror.
logs() {
	use_session
	set +e
	uname -a
	"$ENGINE" version
	"$ENGINE" info
	"$ENGINE" ps -a
	"$ENGINE" volume ls
	"$ENGINE" image ls -a
	echo "== refused by AppArmor or seccomp, killed for memory"
	sudo dmesg | grep -iE 'apparmor="DENIED"|seccomp|oom' | tail -50
	echo "== the engine's service"
	[ "$ENGINE" = podman ] || sudo journalctl -u docker --no-pager -n 100
	"$ENGINE" system df -v | head -60
	df -hT
	df -i /
	[ ! -f "$MIRROR_LOG" ] || {
		echo "== the mirror"
		tail -50 "$MIRROR_LOG"
	}
	return 0
}

case "${1:-}" in
check) check ;;
prepare)
	only_throwaway
	prepare "${@:2}"
	;;
test)
	only_throwaway
	run_test "${2:?is the name of a test}"
	;;
core)
	only_throwaway
	run_tests -p apvm-core --lib -- "${2:?is a part of the names of tests}"
	;;
logs)
	only_throwaway
	logs
	;;
*)
	usage
	exit 2
	;;
esac
