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
