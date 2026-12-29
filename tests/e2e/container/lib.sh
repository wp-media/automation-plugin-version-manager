# shellcheck shell=bash
#
# lib.sh — what the scripts of this folder share. Sourced by them, never run. Works with
# macOS' bash 3.2.
#
# The caller has set -euo pipefail. Sets ROOT, SOURCES, ENGINE and STATE, a folder of the
# job's for all that the scripts keep.

ROOT="$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." >/dev/null && pwd)"
# shellcheck disable=SC2034 # used by the scripts
SOURCES="$ROOT/crates/container/src"
ENGINE="${APVM_E2E_CONTAINER:?is docker or podman}"
STATE="${RUNNER_TEMP:?is a folder for temporary files}/apvm-container"

# fail TITLE TEXT — ends the script with an error that GitHub shows at the top of the run.
fail() {
	echo "::error title=$1::$2" >&2
	exit 1
}

# only_throwaway — ends the script on a machine that may be somebody's. The tests in Rust
# have the same rule: crates/container/tests/common/mod.rs.
only_throwaway() {
	[ "${GITHUB_ACTIONS:-}" = true ] || [ "${APVM_E2E_THROWAWAY:-}" = 1 ] ||
		fail "Not a throwaway machine" "this changes the machine's engine: see the head of $0"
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

# fetch URL SHA256 FILE — downloads FILE and checks it.
fetch() {
	local check="sha256sum"
	command -v "$check" >/dev/null || check="shasum -a 256" # an older macOS
	curl -fsSL --retry 5 --retry-all-errors --max-time 600 -o "$3" "$1"
	echo "$2  $3" | $check -c -
}

# pulled SECONDS COMMAND… — runs a command that pulls an image, three times at most, until
# it succeeds. Only a failed pull is tried again, each time told as a warning, and only
# before SECONDS are over. COMMAND has in $LEFT how many of them are left; it must keep to
# them itself, as macOS has no `timeout`. Its errors are printed when it ends.
pulled() {
	local end=$((SECONDS + $1)) try=1 status said="$STATE/pulled.log"
	shift
	while :; do
		status=0
		# shellcheck disable=SC2034 # for COMMAND
		LEFT=$((end - SECONDS))
		"$@" 2>"$said" || status=$?
		cat "$said" >&2
		[ "$status" != 0 ] || return 0
		# Podman's words, whatever the reason: a full disk fails the next time too
		grep -q 'failed to pull ' "$said" || return "$status"
		[ "$try" -lt 3 ] && [ $((SECONDS + 10)) -lt "$end" ] || return "$status"
		try=$((try + 1))
		echo "::warning title=Pulled again::try $try of 3, after status $status: $(tail -1 "$said")" >&2
		sleep 5
	done
}

# is_linux — whether the engine runs on this machine; on macOS it has one of its own.
is_linux() {
	[ "$(uname -s)" = Linux ]
}

# is_windows — whether this is Git's bash.
is_windows() {
	case "$(uname -s)" in MINGW* | MSYS*) ;; *) return 1 ;; esac
}

# use_session — lets this shell's programs find the user's own systemd, whether or
# not they run in a login session, which would say so. Only for Podman on Linux.
use_session() {
	if [ "$ENGINE" = podman ] && is_linux; then
		XDG_RUNTIME_DIR="/run/user/$(id -u)"
		export XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
	fi
}

# set_docker FILTER [NAME VALUE] — changes Docker's settings with a filter of jq, which
# may use $NAME, and starts it anew. What is set already is kept: the runner has some.
set_docker() {
	local settings=/etc/docker/daemon.json
	{ sudo cat "$settings" 2>/dev/null || echo '{}'; } |
		jq --arg "${2:-_}" "${3:-}" "$1" >"$STATE/daemon.json"
	sudo mkdir -p "${settings%/*}"
	sudo install -m 0644 "$STATE/daemon.json" "$settings"
	sudo systemctl restart docker
}

# kept — prints how many bytes the engine keeps on the disk, with all its images,
# containers and volumes. Fails if that is nothing: its data is elsewhere then.
kept() {
	local folders="/var/lib/docker /var/lib/containerd"
	[ "$ENGINE" = docker ] || folders="$HOME/.local/share/containers"
	# shellcheck disable=SC2086 # two folders. One that vanishes meanwhile is no error
	{ sudo du -scxB1 $folders 2>/dev/null || true; } | awk 'END { if ($1 + 0 == 0) exit 1; print $1 }'
}

# mb BYTES — prints them as MB (10⁶).
mb() {
	echo "$(($1 / 1000000)) MB"
}

# run_tests SELECTION… [-- NAME…] — runs tests with `cargo test SELECTION`, one after the
# other: they look at all that the engine has. All those of the selection or, of these,
# those with a NAME in theirs. A test that did not run is a failure: `cargo test` is
# content with none.
run_tests() {
	local listed ran only=() selection=() output="$STATE/tests.log"
	while [ $# -gt 0 ] && [ "$1" != -- ]; do
		selection+=("$1")
		shift
	done
	[ $# = 0 ] || only=("${@:2}")
	mkdir -p "$STATE"
	use_session
	cd "$ROOT" || return 1
	# "${only[@]+…}": an empty array is unset for bash 3.2
	listed=$(cargo test --locked "${selection[@]}" -- "${only[@]+"${only[@]}"}" --list --format terse |
		grep -c ': test$') || fail "No tests" "none in: ${selection[*]} ${only[*]-}"
	cargo test --locked "${selection[@]}" -- "${only[@]+"${only[@]}"}" \
		--include-ignored --test-threads=1 --nocapture 2>&1 | tee "$output"
	ran=$(sed -n 's/^test result: ok\. \([0-9]*\) passed; 0 failed; 0 ignored;.*/\1/p' "$output" | tail -1)
	[ "$ran" = "$listed" ] ||
		fail "Tests did not run" "${ran:-an unknown number} of $listed: ${selection[*]} ${only[*]-}"
}
