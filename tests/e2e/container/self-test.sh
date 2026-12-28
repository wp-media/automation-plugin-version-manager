#!/usr/bin/env bash
#
# self-test.sh — tests of this folder's scripts without an engine, the network or GitHub:
# the guards that notice a test that did not run, the judgement of costs, the issues.
# Stand-ins for `cargo`, `gh`, `skopeo` and `curl` come first on PATH.
set -euo pipefail

HERE="$(CDPATH='' cd -- "$(dirname -- "$0")" >/dev/null && pwd)"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
export RUNNER_TEMP="$WORK" APVM_E2E_CONTAINER=docker APVM_E2E_THROWAWAY=1
unset GITHUB_ACTIONS GITHUB_RUN_ID
PASSED=0
FAILED=0

# check NAME WANTED IS — compares two texts.
check() {
	if [ "$2" = "$3" ]; then
		PASSED=$((PASSED + 1))
	else
		FAILED=$((FAILED + 1))
		printf 'FAILED: %s\n  wanted: %s\n  is:     %s\n' "$1" "$2" "$3"
	fi
}

# has NAME PATTERN TEXT — fails unless a line of TEXT matches PATTERN.
has() {
	check "$1: $2" yes "$(grep -qE -- "$2" <<<"$3" && echo yes || echo "$3")"
}

# stand_in NAME — makes a program of what stdin has.
stand_in() {
	mkdir -p "$WORK/bin"
	cat >"$WORK/bin/$1"
	chmod +x "$WORK/bin/$1"
}

# call SCRIPT FUNCTION ARGUMENTS… — runs a function of a script; prints what it says, then
# its status.
call() {
	local file="$WORK/${1%.sh}-functions.sh"
	# The script without its last part, which runs a command, and found from here
	sed -e "s|\$(dirname -- \"\$0\")|$HERE|" -e '/^case "\${1:-}" in/,$d' -e '/^only_throwaway$/d' \
		"$HERE/$1" >"$file"
	# shellcheck disable=SC2016 # for the inner shell
	PATH="$WORK/bin:$PATH" bash -c '. "$1"; shift; "$@"' "$1" "$file" "${@:2}" 2>&1 &&
		echo "status 0" || echo "status $?"
}

stand_in cargo <<'SH'
#!/bin/sh
case " $* " in
*" --list "*) printf '%b' "$LISTED" ;;
*) printf '%b' "$RAN"; exit "${STATUS:-0}" ;;
esac
SH
stand_in gh <<'SH'
#!/bin/sh
printf '%s\n' "$*" >>"$GH_LOG"
[ "$1 $2" != "${GH_FAIL:-}" ] || exit 1
case "$1 $2" in
"issue list") echo "${ISSUE:-}" ;;
"issue view") printf '%s\n' "${OLD:-}" ;;
esac
SH
stand_in skopeo <<'SH'
#!/bin/sh
for image; do :; done
printf '%s' "$image"
SH
stand_in curl <<'SH'
#!/bin/sh
echo '{"stable": [{"version": "99.0.0"}, {"version": "2.2.34"}]}'
SH
export GH_LOG="$WORK/gh.log" LISTED RAN STATUS ISSUE OLD GH_FAIL
STATUS=0 ISSUE='' OLD='' GH_FAIL=''

# --- lib.sh: a test that did not run ----------------------------------------------------
ok='test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 1s\n'
LISTED='a: test\nb: test\n' RAN=$ok
has "all ran" '^status 0$' "$(call ci.sh run_tests -p x --test y)"
has "all ran, with names" '^status 0$' "$(call ci.sh run_tests -p x --lib -- a b)"
RAN=${ok/2 passed/1 passed}
has "one did not run" 'Tests did not run.*1 of 2: -p x -- *a?$|Tests did not run.*1 of 2' "$(call ci.sh run_tests -p x)"
RAN=${ok/0 ignored/1 ignored}
has "one was ignored" 'Tests did not run' "$(call ci.sh run_tests -p x)"
RAN='nothing\n'
has "no result" 'Tests did not run' "$(call ci.sh run_tests -p x)"
RAN=$ok STATUS=101
has "cargo failed" '^status 101$' "$(call ci.sh run_tests -p x)"
LISTED='' STATUS=0
has "no tests" 'No tests' "$(call ci.sh run_tests -p x)"

# --- ci.sh ------------------------------------------------------------------------------
has "every test file has a step" '^status 0$' "$(call ci.sh check)"
images=$(call ci.sh images 7.4 8.3)
has "images" '^library/alpine:3.23$' "$images"
check "images: each pinned" 3 "$(grep -cE '^library/(alpine|php)@sha256:[0-9a-f]{64}$' <<<"$images")"
has "images: an unknown PHP" 'No pinned PHP' "$(call ci.sh images 5.6)"
has "no mirror" 'No mirror' "$(call ci.sh run_test run_e2e)"
has "no such test" 'No such test' "$(call ci.sh run_test nope)"
for script in "ci.sh logs" "builds.sh clean" "pins.sh measure"; do
	# shellcheck disable=SC2086 # the script and its command
	said=$(APVM_E2E_THROWAWAY='' "$HERE/"$script 2>&1) || true
	has "$script on a machine of somebody" 'Not a throwaway machine' "$said"
done

# --- builds.sh --------------------------------------------------------------------------
mkdir -p "$WORK/apvm-container/builds"
# is_net NAME WANTED MESSAGE — whether a failure with MESSAGE is one of the network.
is_net() {
	echo "{\"message\": \"$3\"}" >"$WORK/apvm-container/builds/build.json"
	check "$1" "status $2" "$(call builds.sh is_network)"
}
is_net "GitHub does not answer" 0 "curl: (28) Operation timed out after 300 s"
is_net "Composer's words" 0 "curl error 6 while downloading https://repo.packagist.org/p2/a.json"
is_net "npm's words" 0 "npm error code ECONNRESET"
is_net "npm, a busy server" 0 "npm error 503 Service Unavailable"
is_net "a limit" 0 "HTTP/2 429 "
is_net "a package that does not exist" 1 "npm error code E404"
is_net "a full disk" 1 "write /work/x: No space left on device"
is_net "a full disk, curl's words" 1 "curl: (23) Failure writing output to destination"
is_net "the engine is gone" 1 "failed to connect to the docker API: connection refused"
is_net "apvm's own limit" 1 "the build took longer than 3600 s"

# apvm's stand-in fails until it was called $GOOD times
cat >"$WORK/bin/apvm" <<'SH'
#!/bin/sh
[ "$1" = build ] || exit 0
echo x >>"$CALLS"
if [ "$(wc -l <"$CALLS")" -lt "$GOOD" ]; then echo "{\"message\": \"$WHY\"}"; exit 1; fi
echo '{"artifacts": [{"path": "/out/a.zip"}]}'
SH
chmod +x "$WORK/bin/apvm"
printf '#!/bin/sh\n' >"$WORK/bin/sleep"
chmod +x "$WORK/bin/sleep"
export CALLS="$WORK/calls" GOOD WHY APVM="$WORK/bin/apvm"
# built GOOD WHY — runs a build; prints how often apvm was called, then what was said.
built() {
	: >"$CALLS"
	GOOD=$1 WHY=$2 said=$(call builds.sh build p ref)
	echo "calls $(wc -l <"$CALLS" | tr -d ' ')"
	echo "$said"
}
said=$(built 1 "")
has "a good build: once" '^calls 1$' "$said"
has "a good build: its zip" '^/out/a.zip$' "$said"
said=$(built 2 "npm error code ETIMEDOUT")
has "a failed download: twice" '^calls 2$' "$said"
has "a failed download: told" '::warning title=Built again' "$said"
has "a failed download: its zip" '^/out/a.zip$' "$said"
said=$(built 3 "npm error code ETIMEDOUT")
has "two failed downloads: no third" '^calls 2$' "$said"
has "two failed downloads" 'Build failed' "$said"
said=$(built 2 "No space left on device")
has "another failure: once" '^calls 1$' "$said"
has "another failure" 'Build failed' "$said"

# compared DIFFERENT — runs `compare` with stand-ins for all that needs a network. Of the
# builds in a container the first DIFFERENT ones hold something else than the system's.
compared() {
	local builds="$WORK/builds-functions.sh"
	: >"$CALLS"
	cat >"$WORK/stand-ins.sh" <<'SH'
. "$1"
cloned() { mkdir -p "$3" && echo " * Requires PHP: 7.4" >"$3/wp-rocket.php"; }
image_composer() { :; }
commit() { :; }
in_container() { :; }
php() { echo 8.3; }
unpack() { rm -rf "$2" && mkdir -p "$2" && cp "$1" "$2/file"; }
build() {
	echo '{"container": {"php": "8.3"}}' >"$WORK/build.json"
	echo same >"$WORK/zip"
	[ "$5" = --no-container ] || echo x >>"$CALLS"
	[ "$5" = --no-container ] || [ "$(wc -l <"$CALLS")" -gt "$DIFFERENT" ] || echo other >"$WORK/zip"
	echo "$WORK/zip"
}
compare
SH
	DIFFERENT=$1 PATH="$WORK/bin:$PATH" bash "$WORK/stand-ins.sh" "$builds" 2>&1 &&
		echo "status 0" || echo "status $?"
}
said=$(compared 0)
has "the same" '^status 0$' "$said"
check "the same: compared once" 0 "$(grep -c 'Compared again' <<<"$said" || true)"
said=$(compared 1)
has "a library released in between" '^status 0$' "$said"
has "a library released in between: told" 'Compared again' "$said"
has "two results" 'Two results' "$(compared 2)"

# --- pins.sh ----------------------------------------------------------------------------
check "versions" "7.4 8.0 8.1 8.2 8.3 8.4 8.5 status 0" "$(call pins.sh versions | tr '\n' ' ' | sed 's/ $//')"
has "a pin" '^sha256:[0-9a-f]{64}$' "$(call pins.sh pin_of 8.0)"
cost='Cost { engine: Docker, download: 90000000, peak: 363000000, kept: 205000000 }'
check "told" "363000000 status 0" "$(call pins.sh told peak "$cost" | xargs)"
for case in "100 status 0" "50 status 0" "101 status 1" "49 status 1"; do
	said=$(call pins.sh judge 7.4 kept 100000000 "${case%% *}000000")
	has "judge ${case%% *} of 100" "^${case#* }\$" "$said"
done
said=$(call pins.sh newer)
check "all pins are behind" 9 "$(grep -c '^newer: ' <<<"$said")"
has "Composer" '^newer: Composer: pinned [0-9.]+, now 99.0.0$' "$said"
check "a pin that is the newest" "status 0" "$(call pins.sh compare_pin x 1 1)"

: >"$GH_LOG"
has "nothing failed, no issue" '^status 0$' "$(call pins.sh tell_failed)"
check "nothing failed: only looked" 1 "$(grep -c '^issue' "$GH_LOG")"
ISSUE=7
call pins.sh tell_failed >/dev/null
has "closed" '^issue close 7 --comment Every job succeeded' "$(cat "$GH_LOG")"
: >"$GH_LOG"
ISSUE=''
call pins.sh tell_failed "disk" "macos" >/dev/null
has "opened" '^issue create --title Container builds: the weekly check failed' "$(cat "$GH_LOG")"
has "opened with each job" '^failed: macos$' "$(cat "$GH_LOG")"
: >"$GH_LOG"
ISSUE=7 OLD=$'text\nfailed: disk'
call pins.sh tell_failed disk >/dev/null
has "refreshed" '^issue edit 7' "$(cat "$GH_LOG")"
check "the same: no comment" 0 "$(grep -c '^issue comment' "$GH_LOG" || true)"
call pins.sh tell_failed macos >/dev/null
has "another: a comment" '^issue comment 7' "$(cat "$GH_LOG")"
GH_FAIL="issue list"
: >"$GH_LOG"
has "a failed lookup" 'issue sync failed' "$(call pins.sh tell_failed disk)"
check "a failed lookup: no second issue" 0 "$(grep -c '^issue create' "$GH_LOG" || true)"

echo "self-test: $PASSED passed, $FAILED failed"
[ "$FAILED" = 0 ]
