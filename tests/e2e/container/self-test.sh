#!/usr/bin/env bash
#
# self-test.sh — tests of this folder's scripts without an engine, the network or GitHub:
# the guards that notice a test that did not run, the judgement of costs, what gets a second
# try, and the workflows. Stand-ins for `cargo`, `skopeo` and `curl` come first on PATH.
# CI lints with ubuntu-24.04's shellcheck 0.9.0, which reports more than newer ones: try it.
set -euo pipefail

HERE="$(CDPATH='' cd -- "$(dirname -- "$0")" >/dev/null && pwd)"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
export RUNNER_TEMP="$WORK" APVM_E2E_CONTAINER=docker APVM_E2E_THROWAWAY=1
unset GITHUB_ACTIONS GITHUB_STEP_SUMMARY
ROOT="$HERE/../../.."
WORKFLOWS="$ROOT/.github/workflows"
TRY="$WORKFLOWS/container-pins-try.yml"
SCHEDULED=(container-pins.yml container-pins-try.yml qa-pins.yml cancelled-is-failed.yml)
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

# functions_of SCRIPT — writes the functions of a script to a file and prints its path.
functions_of() {
	local file="$WORK/${1%.sh}-functions.sh"
	# The script without its last part, which runs a command, and found from here
	sed -e "s|\$(dirname -- \"\$0\")|$HERE|" -e '/^case "\${1:-}" in/,$d' -e '/^only_throwaway$/d' \
		"$HERE/$1" >"$file"
	echo "$file"
}

# call SCRIPT FUNCTION ARGUMENTS… — runs a function of a script; prints what it says, then
# its status.
call() {
	local file
	file=$(functions_of "$1")
	# shellcheck disable=SC2016 # for the inner shell
	PATH="$WORK/bin:$PATH" bash -c '. "$1"; shift; "$@"' "$1" "$file" "${@:2}" 2>&1 &&
		echo "status 0" || echo "status $?"
}

# call_to_end SCRIPT FUNCTION ARGUMENTS… — like `call`, for a function that starts programs
# in the background: also waits, however the function ends, until they have ended, so that
# all they write is there. Status 124 if that takes a minute.
call_to_end() {
	local file
	file=$(functions_of "$1")
	# shellcheck disable=SC2016 # for the inner shell
	PATH="$WORK/bin:$PATH" timeout -k 10 60 bash -c '. "$1"; shift; trap wait EXIT; "$@"' \
		"$1" "$file" "${@:2}" 2>&1 && echo "status 0" || echo "status $?"
}

# jobs_of WORKFLOW — prints the names of the jobs in one of $WORKFLOWS.
jobs_of() {
	sed '1,/^jobs:$/d' "$WORKFLOWS/$1" | sed -n 's/^  \([A-Za-z_][A-Za-z0-9_-]*\):$/\1/p'
}

# job_of WORKFLOW JOB — prints the text of one of them, without what is between it and the
# next.
job_of() {
	sed '1,/^jobs:$/d' "$WORKFLOWS/$1" | awk -v job="  $2:" '/^  [A-Za-z_]/ { on = $0 == job } on && /^    / '
}

stand_in cargo <<'SH'
#!/bin/sh
case " $* " in
*" --list "*) printf '%b' "$LISTED" ;;
*) printf '%b' "$RAN"; exit "${STATUS:-0}" ;;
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
# Not this machine's engine and resolver. The engine has $IMAGES
stand_in docker <<'SH'
#!/bin/sh
case "$1" in
image) printf '%b' "${IMAGES:-}" ;;
run) echo "docker $*"; exit 125 ;;
esac
SH
stand_in getent <<'SH'
#!/bin/sh
echo "address of $2"
SH
export IMAGES=''
export LISTED RAN STATUS=0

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
# Its engine is a stand-in, and there is no mirror
stand_in sudo </dev/null
for script in ci.sh macos.sh windows.sh; do
	has "$script logs never fails" '^status 0$' "$(call "$script" logs)"
done
for script in "ci.sh logs" "builds.sh clean" "pins.sh measure"; do
	# shellcheck disable=SC2086 # the script and its command
	said=$(PATH="$WORK/bin:$PATH" APVM_E2E_THROWAWAY='' "$HERE/"$script 2>&1) || true
	has "$script on a machine of somebody" 'Not a throwaway machine' "$said"
done

# A step that hangs must end before its job does: as a failure, and the others run then. A
# job at its own limit makes the run cancelled, not red, whatever follows
for file in "${SCHEDULED[@]}"; do
	for job in $(jobs_of "$file"); do
		limits=$(job_of "$file" "$job")
		# One that calls a workflow, or has the steps of another
		grep -q '^    steps:\( &[a-z]*\)\{0,1\}$' <<<"$limits" || continue
		of_job=$(sed -n 's/^    timeout-minutes: \([0-9]*\)$/\1/p' <<<"$limits")
		of_steps=$(sed -n 's/^        timeout-minutes: \([0-9]*\)$/\1/p' <<<"$limits" | paste -sd+ -)
		# With 4 minutes for the runner's own set-up and clean-up
		check "$file, $job: the limits of the steps fit into the job's" yes \
			"$([ $((of_steps)) -gt 0 ] && [ $((of_steps + 4)) -le "${of_job:-0}" ] && echo yes || echo "$of_steps, $of_job")"
		check "$file, $job: each step has a limit" "$(grep -c '^      - ' <<<"$limits")" \
			"$(grep -c '^        timeout-minutes: ' <<<"$limits")"
	done
done
check "QA pins: both tries have the same limit" 1 \
	"$(for job in first second; do job_of qa-pins.yml "$job" | grep '^    timeout-minutes: '; done | sort -u | wc -l | tr -d ' ')"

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
is_net "a refused connection" 0 "curl error 7 while downloading https://api.github.com/x: Failed to connect to api.github.com:443 after 0 ms: Could not connect to server"

# host_of NAME WANTED MESSAGE — the host that a failure with MESSAGE is about.
host_of() {
	echo "{\"message\": \"See https://getcomposer.org/root-version. $3\"}" >"$WORK/apvm-container/builds/build.json"
	check "$1" "$2 status 0" "$(call builds.sh failed_host | xargs)"
}
host_of "Composer's host" codeload.github.com "curl error 7 while downloading https://codeload.github.com/x/y: Failed to connect"
host_of "curl's host" getcomposer.org "curl: (7) Failed to connect to getcomposer.org port 443: Could not connect to server"
host_of "a name that is not known" repo.packagist.org "curl: (6) Could not resolve host: repo.packagist.org"
host_of "npm's host" registry.npmjs.org "npm error request to https://registry.npmjs.org/a failed, reason: ETIMEDOUT"
host_of "Alpine's host" dl-cdn.alpinelinux.org "WARNING: fetching https://dl-cdn.alpinelinux.org/alpine/v3.23/main: temporary error (try again later)"
host_of "no host" api.github.com "HTTP/2 429 "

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
has "a failed download: the network" '^address of api.github.com$' "$said"
has "a failed download: no image to ask from" 'no image' "$said"
IMAGES='alpine:3\nlocalhost/apvm-build:0-base\nlocalhost/apvm-build:0-php7.4\n'
said=$(built 2 "npm error code ETIMEDOUT")
has "a failed download: from a container" '^docker run --rm localhost/apvm-build:0-base sh -c ' "$said"
has "a failed download: a container that fails is no matter" '^/out/a.zip$' "$said"
said=$(built 3 "npm error code ETIMEDOUT")
has "two failed downloads: no third" '^calls 2$' "$said"
has "two failed downloads" 'Build failed' "$said"
said=$(built 2 "No space left on device")
has "another failure: once" '^calls 1$' "$said"
check "another failure: nothing about the network" 0 "$(grep -c '^address of' <<<"$said" || true)"
has "another failure" 'Build failed' "$said"

# A runner that sends a host to a proxy of its own, which Podman's containers cannot reach.
# $HERE_IS and $THERE_IS are the addresses that the runner and a container get.
stand_in getent <<'SH'
#!/bin/sh
printf '%b' "$HERE_IS"
SH
stand_in podman <<'SH'
#!/bin/sh
case "$1" in
image) printf '%b' "$IMAGES" ;;
run)
	[ -n "$THERE_IS" ] || exit 125
	echo "* connect to $THERE_IS port 443 from 127.0.0.1 port 39382 failed: ${ENDS:-Connection refused}" ;;
esac
SH
cp "$WORK/bin/podman" "$WORK/bin/docker"
export HERE_IS THERE_IS ENDS=''
refused="Command 'cd /work && composer install' failed with exit code Some(100): x\\n  Failed to download a from dist: curl error 7 while downloading https://api.github.com/a: Failed to connect to api.github.com:443 after 0 ms: Could not connect to server\\n\\nIn CurlDownloader.php line 580:"
# proxied NAME CALLS PATTERN WHY [ENGINE] — a build that fails with WHY each time: how often
# apvm is called, and a pattern of what is said.
proxied() {
	: >"$CALLS"
	stand_in apvm <<'SH'
#!/bin/sh
echo x >>"$CALLS"
echo "{\"error\": {\"message\": \"$WHY\"}}"
exit 1
SH
	said=$(WHY=${4//\\n/\\\\n} APVM_E2E_CONTAINER=${5:-podman} call builds.sh build p ref)
	check "$1: calls" "$2" "$(wc -l <"$CALLS" | tr -d ' ')"
	has "$1" "$3" "$said"
}
# at HERE THERE — the addresses.
at() {
	HERE_IS="$1 STREAM api.github.com\n$1 DGRAM\n" THERE_IS=$2
}
at 127.0.0.2 127.0.0.2
proxied "a proxy of the runner" 1 '^::warning title=Not tested on this runner::.* ended at: p ref\. The runner sends api.github.com' "$refused"
has "a proxy of the runner: no failure" '^status 0$' "$said"
check "a proxy of the runner: no error" 0 "$(grep -c '::error' <<<"$said" || true)"
# As Imagify's own script and another curl say it
other=${refused/cd \/work && composer install/bash bin/build-zip.sh a.zip}
other=${other/com:443/com port 443}
proxied "in other words" 1 '^status 0$' "${other/Could not connect to server/Connection refused}"
at ::1 ::1
proxied "a proxy at ::1" 1 '^status 0$' "$refused"
at 127.0.0.2 127.0.0.2
proxied "Docker" 2 'title=Build failed' "$refused" docker
at 127.0.0.2 192.0.2.1
proxied "a loopback only on the runner" 2 'title=Build failed' "$refused"
at 192.0.2.1 127.0.0.2
proxied "a loopback only in the container" 2 'title=Build failed' "$refused"
HERE_IS='127.0.0.2 STREAM\n192.0.2.1 STREAM\n'
proxied "a loopback beside a real address" 2 'title=Build failed' "$refused"
HERE_IS=''
proxied "no address on the runner" 2 'title=Build failed' "$refused"
at 127.0.0.2 ''
proxied "a container that does not start" 2 'title=Build failed' "$refused"
at 127.0.0.2 127.0.0.2
ENDS='Connection timed out' proxied "not refused, but silent" 2 'title=Build failed' "$refused"
IMAGES='' proxied "no image to ask from" 2 'title=Build failed' "$refused"
proxied "another failure" 1 'title=Build failed' "No space left on device"
proxied "refused on the way, failed for something else" 2 'title=Build failed' "${refused/Some(100)/Some(1)}"
proxied "no route is not refused" 2 'title=Build failed' "${refused/Could not connect to server/No route to host}"
proxied "refused, but Composer did not end for it" 2 'title=Build failed' "${refused/In CurlDownloader/In Other}"
proxied "refused, and another download timed out" 2 'title=Build failed' "$refused\\ncurl error 28 while downloading https://a.example"
proxied "refused, and a package is not there" 2 'title=Build failed' "$refused\\nThe file could not be downloaded (HTTP/2 404)"
proxied "refused by two hosts" 2 'title=Build failed' "$refused\\n${refused//api.github.com/b.example}"
# The status alone is no excuse
check "a status of 75 by itself" "status 75" "$(call builds.sh exit 75)"

# The mounts of a running container are printed, in bounds, and are never a failure
stand_in podman <<'SH'
#!/bin/sh
case "$1" in
info) echo "a system" ;;
ps) echo 0123 ;;
exec) [ "$2 $3 $4" = "0123 sh -c" ] && yes "$MOUNT" ;;
esac
SH
said=$(MOUNT='1 0 / /' APVM_E2E_CONTAINER=podman call builds.sh tell_mounts)
has "mounts: whose" '^== a system$' "$said"
has "mounts: they" '^1 0 / /$' "$said"
has "mounts: no failure" 'status 0$' "$said"
check "mounts: in bounds" yes "$([ "${#said}" -lt 20100 ] && echo yes || echo "${#said}")"

# engine_says PS VOLUME IMAGE — a docker that runs these shell commands for these of its own.
engine_says() {
	stand_in docker <<<"#!/bin/sh
case \"\$1\" in ps) $1 ;; volume) $2 ;; image) $3 ;; esac"
}
# is_left NAME WANTED — whether builds.sh thinks that nothing is left (0).
is_left() {
	check "$1" "status $2" "$(call builds.sh is_empty)"
}
engine_says : : :
is_left "nothing is left" 0
engine_says "echo 0123" : :
is_left "a container is left" 1
engine_says : "echo v" :
is_left "a volume is left" 1
engine_says "exit 1" : :
is_left "no answer about containers" 1
engine_says : "exit 1" :
is_left "no answer about volumes" 1
engine_says "exit 1" "exit 1" :
has "no answer: a failure" '^::error title=Something is left::after x, or docker does not answer' \
	"$(call builds.sh nothing_is_left x)"

# The engine's data in another place is not "nothing kept"
stand_in sudo <<'SH'
#!/bin/sh
printf '%b' "$USED"
SH
export USED
USED='5\t/a\n7\ttotal\n'
check "kept" "7 status 0" "$(call builds.sh kept | xargs)"
USED='0\ttotal\n'
check "kept: nothing" "status 1" "$(call builds.sh kept)"

# What the engine keeps, in MB, each time it is asked; the last one for good
stand_in sudo <<'SH'
#!/bin/sh
echo x >>"$CALLS"
now=$(echo "$SIZES" | awk -v n="$(wc -l <"$CALLS")" '{ print $(n < NF ? n : NF) }')
[ "$now" = none ] || printf '%s000000\ttotal\n' "$now"
SH
CALLS="$WORK/calls-kept"
export SIZES
# grown NAME PATTERN SIZES [BEFORE] — what `not_grown` says with a slack of 100 MB, if
# before it were 626 MB.
grown() {
	: >"$CALLS"
	has "$1" "$2" "$(SIZES=$3 call builds.sh not_grown x "${4-626000000}" 100000000)"
}
grown "kept: less" '^status 0$' 602
grown "kept: much less" '^status 0$' 141
grown "kept: the same" '^status 0$' 626
grown "kept: a little more" '^status 0$' 726
grown "kept: too much more" "^::error title=The engine's data grew::x: 727 MB instead of 626 MB" 727
check "kept: too much more: asked for 2 minutes" 25 "$(wc -l <"$CALLS" | tr -d ' ')"
grown "kept: more, until it is removed" '^status 0$' "1400 900 640"
grown "kept: no number" '^::error title=Size not known' none
grown "kept: no number after the first" '^::error title=Size not known' "1400 none"
grown "kept: no number before" '^::error title=Size not known' 626 ''
# at_rest NAME WANTED SIZES — what `kept_at_rest` waits for.
at_rest() {
	: >"$CALLS"
	check "$1" "$2" "$(SIZES=$3 call builds.sh kept_at_rest | xargs)"
}
at_rest "at rest: at once" "141000000 status 0" 141
at_rest "at rest: when it falls no more" "141000000 status 0" "626 611 300 142 141 1"
at_rest "at rest: no number" "status 1" none
at_rest "at rest: no number after the first" "status 1" "626 none"
at_rest "at rest: after 2 minutes" "152000000 status 0" "$(seq 200 -2 2 | xargs)"

# in_a_row SIZES IMAGES — runs `disk 2` without real builds; IMAGES is a shell command of
# the engine's stand-in for its images, $ROW a file that is there after the first build.
in_a_row() {
	: >"$CALLS"
	rm -f "$WORK/row"
	engine_says : : "$2"
	cat >"$WORK/row.sh" <<'SH'
. "$1"
df() { :; }
stat() { echo "1 * 1"; }
cloned() { :; }
build() { touch "$ROW"; }
disk 2
SH
	SIZES=$1 ROW="$WORK/row" PATH="$WORK/bin:$PATH" bash "$WORK/row.sh" "$(functions_of builds.sh)" 2>&1 &&
		echo "status 0" || echo "status $?"
}
two='echo b; echo a'
has "builds in a row" '^status 0$' "$(in_a_row "626 141" "$two")"
has "builds in a row: compared with the engine at rest" 'grew::after 2 builds: 626 MB instead of 141 MB' \
	"$(in_a_row "626 141 141 626" "$two")"
# shellcheck disable=SC2016 # for the stand-in
{
	has "builds in a row: an image is gone" "^::error title=The engine's images changed::after 2 builds: a instead of a b" \
		"$(in_a_row 141 'echo a; [ -e "$ROW" ] || echo b')"
	has "builds in a row: an image is new" "^::error title=The engine's images changed" \
		"$(in_a_row 141 'echo a; [ ! -e "$ROW" ] || echo b')"
	has "builds in a row: no answer about images" '^::error title=Images not known::after' \
		"$(in_a_row 141 'echo a; [ ! -e "$ROW" ] || exit 1')"
}
has "builds in a row: no image before" '^::error title=Images not known::before' "$(in_a_row 141 :)"
has "builds in a row: no number before" '^::error title=Size not known::before' "$(in_a_row none "$two")"
CALLS="$WORK/calls"
stand_in sudo </dev/null

mkdir "$WORK/three"
touch "$WORK/three/a" "$WORK/three/b" "$WORK/three/c"
check "enough files" "3 status 0" "$(call builds.sh has_files "$WORK/three" 3 | xargs)"
has "a zip that lacks files" '^::error title=Files are missing::.* has 3, not 4 or more' \
	"$(call builds.sh has_files "$WORK/three" 4)"

# where SAID PATTERN FUNCTION — what a function thinks of a build with that `container`.
where() {
	echo "$1" >"$WORK/apvm-container/builds/build.json"
	has "$3: $1" "$2" "$(call builds.sh "$3")"
}
where '{"container": null}' '^status 0$' on_system
where '{"container": {"engine": "docker"}}' 'Not on the system' on_system
where '{}' 'Not on the system' on_system
where '{"container": {"engine": "docker"}}' '^status 0$' in_container
where '{"container": null}' 'Not in a container' in_container

# GitHub is asked again; what is left of a failure is not taken for a clone
stand_in git <<'SH'
#!/bin/sh
case " $* " in
*" init "*) mkdir -p "$3" ;;
*" fetch "*) echo x >>"$CALLS"; [ "$(wc -l <"$CALLS")" -ge "$GOOD" ] ;;
esac
SH
: >"$CALLS"
check "a clone, the third time" "status 0" "$(GOOD=3 call builds.sh cloned r c "$WORK/clone")"
: >"$CALLS"
has "no clone" 'title=No clone' "$(GOOD=4 call builds.sh cloned r c "$WORK/no-clone")"
check "no clone: three times" 3 "$(wc -l <"$CALLS" | tr -d ' ')"
check "no clone: nothing is left" no "$([ -e "$WORK/no-clone" ] && echo yes || echo no)"
rm "$WORK/bin/git"

# results SCRIPT… — what hostile/try.sh writes if all is well, for these scripts.
results() {
	local script
	for script; do
		printf 'ran as %s\nit could read its own files\nan environment\ntried all as %s\n' "$script" "$script"
	done
}
# tried NAME PATTERN — how builds.sh judges the results on stdin. Not behind a pipe: what
# `has` counts would be lost.
tried() {
	cat >"$WORK/results"
	has "$1" "$2" "$(call builds.sh tried_all "$WORK/results")"
}
tried "it tried all" '^status 0$' < <(results npm composer build)
tried "one did not run" 'did not try all::no whole results of build' < <(results npm composer)
tried "one ended early" 'did not try all::no whole results of build' < <(results npm composer build | sed '$d')
tried "its attempts do not work" 'Its attempts do not work' < <(results npm composer build | sed '2d')
tried "it could do harm" 'A script got out' < <(results npm composer build && echo "it could mount")
# try.sh is read here and never run: this is no container, and what it tries may work
attempts=$(sed -n '/^{$/,/^}/p' "$HERE/hostile/try.sh")
check "try.sh: the control goes first" "try \"read its own files\" 'cat package.json'" \
	"$(grep -m1 '^	try ' <<<"$attempts" | tr -d '\t')"
check "try.sh: the last word" "printf '\\ntried all as %s\\n' \"\$1\"" "$(tail -2 <<<"$attempts" | head -1 | tr -d '\t')"

# relay HOW — runs `relayed` behind a relay that cuts builds off ("cut"), does not
# ("whole"), or lets a zip through that is not whole ("part"). $KEPT is what docker does
# when it is asked for images.
relay() {
	stand_in apvm <<'SH'
#!/bin/sh
[ "$1" = build ] || exit 0
mkdir -p "$4"
if [ -n "${DOCKER_HOST:-}" ] && [ "$HOW" = cut ]; then
	echo "the connection to the engine ended before the command did"
	exit 1
fi
if [ "$HOW" = part ]; then echo part; else echo whole; fi >"$4/a.zip"
echo "{\"artifacts\": [{\"path\": \"$4/a.zip\"}], \"container\": {\"engine\": \"docker\"}}"
SH
	stand_in unzip <<'SH'
#!/bin/sh
mkdir -p "$4/imagify"
cp "$RESULTS-$(cat "$2")" "$4/imagify/results"
SH
	results npm composer build >"$WORK/results-whole"
	results npm composer >"$WORK/results-part"
	engine_says : : "${KEPT:-:}"
	HOW=$1 RESULTS="$WORK/results" call builds.sh relayed tcp://127.0.0.1:1
}
said=$(relay cut)
has "a relay that cuts" '^status 0$' "$said"
check "a relay that cuts: no warning" 0 "$(grep -c '::warning' <<<"$said" || true)"
has "a relay that cuts: an image is kept" 'An image of a step that was cut off' "$(KEPT="echo 0123" relay cut)"
has "a relay that cuts: docker does not answer" '^status 1$' "$(KEPT="exit 1" relay cut)"
said=$(relay whole)
has "a relay that was repaired" '^status 0$' "$said"
has "a relay that was repaired: told" '::warning title=The relay cuts nothing off::' "$said"
has "a relay that was repaired: its image stays" '^status 0$' "$(KEPT="echo 0123" relay whole)"
has "a build that is not whole" 'It did not try all' "$(relay part)"
rm "$WORK/bin/unzip"

# compared DIFFERENT [SYSTEM [NAME]] — runs `compare` with stand-ins for all that needs a
# network, as on a SYSTEM of `uname`. Of the builds in a container the first DIFFERENT ones
# hold something else than the system's, in a file with NAME. $SYSTEM_IN and $CONTAINER_IN
# are what the JSON of the two builds says, $LEAST how many files there must be (1).
compared() {
	local builds="$WORK/builds-functions.sh"
	: >"$CALLS"
	cat >"$WORK/stand-ins.sh" <<'SH'
. "$1"
cloned() { mkdir -p "$3" && echo " * Requires PHP: 7.4" >"$3/wp-rocket.php"; }
image_composer() { :; }
commit() { :; }
WP_ROCKET_FILES=${LEAST:-1}
cygpath() { echo "$2"; }
# Without fileinfo, if no ini turns it on, and without $NEVER
php() {
	case "$*" in
	*"'${NEVER:-none}'"*) return 1 ;;
	*"'fileinfo'"*) grep -qsx 'extension=fileinfo' "${PHP_INI_SCAN_DIR:-}/apvm.ini" ;;
	*) echo 8.3 ;;
	esac
}
uname() { echo "$SYSTEM"; }
unpack() { rm -rf "$2" && mkdir -p "$2" && cp "$1" "$2/$(grep -q same "$1" && echo file || echo "$NAME")"; }
build() {
	local where='{"php": "8.3", "engine": "docker"}'
	echo "{\"container\": ${CONTAINER_IN:-$where}}" >"$WORK/build.json"
	[ "$5" != --no-container ] || echo "{\"container\": ${SYSTEM_IN:-null}}" >"$WORK/build.json"
	echo same >"$WORK/zip"
	[ "$5" = --no-container ] || echo x >>"$CALLS"
	[ "$5" = --no-container ] || [ "$(wc -l <"$CALLS")" -gt "$DIFFERENT" ] || echo other >"$WORK/zip"
	echo "$WORK/zip"
}
compare
SH
	DIFFERENT=$1 SYSTEM=${2:-Linux} NAME=${3:-file} PATH="$WORK/bin:$PATH" bash "$WORK/stand-ins.sh" "$builds" 2>&1 &&
		echo "status 0" || echo "status $?"
}
said=$(compared 0)
has "the same" '^status 0$' "$said"
check "the same: compared once" 0 "$(grep -c 'Compared again' <<<"$said" || true)"
said=$(compared 1)
has "a library released in between" '^status 0$' "$said"
has "a library released in between: told" 'Compared again' "$said"
has "two results" 'Two results' "$(compared 2)"
has "the system's build was in a container" 'Not on the system' "$(SYSTEM_IN='{"php": "8.3"}' compared 0)"
has "the container's build was on the system" 'Not in a container' "$(CONTAINER_IN=null compared 0)"
has "the same, but hardly a file" 'Files are missing' "$(LEAST=2 compared 0)"
stand_in diff <<'SH'
#!/bin/sh
echo "diff: a file cannot be read" >&2
exit 2
SH
has "diff fails" 'Nothing was compared' "$(compared 0)"
rm "$WORK/bin/diff"
said=$(compared 2 MINGW64_NT-10.0)
has "Windows: the same names" '^status 0$' "$said"
has "Windows: only names, and it says so" 'the same 1 names of files' "$said"
has "Windows: an extension is turned on" '^extension=fileinfo$' "$said"
check "Windows: only that one" 1 "$(grep -c '^extension=' <<<"$said")"
has "Windows: an extension that is not there" 'No extension' "$(NEVER=sodium compared 0 MINGW64_NT-10.0)"
has "Windows: a file is missing" 'Two results' "$(compared 2 MINGW64_NT-10.0 another)"

# --- windows.sh -------------------------------------------------------------------------
has "in time" '^status 3$' "$(call windows.sh at_most 60 sh -c 'exit 3')"
# Far apart, for a busy machine; the program is stopped at once
said=$(call windows.sh at_most 0.2 "$(type -P sleep)" 60)
has "too slow" 'title=Too slow::more than 0.2 s' "$said"
has "too slow: a failure" '^status 124$' "$said"

# No container may get to the Docker that listens in the network: a rule, before it starts
stand_in wsl <<'SH'
#!/bin/sh
echo "$*" >>"$CALLS"
case "$*" in *"hostname -I"*) echo "192.0.2.7 172.17.0.1" ;; *"iptables -I"*) exit "${NO_RULE:-0}" ;; esac
SH
export GITHUB_ENV="$WORK/github-env"
# Each case has a file of its own. Docker is started in the background
CALLS="$WORK/calls-rule"
: >"$CALLS"
has "Docker in WSL" '^status 0$' "$(call_to_end windows.sh start_docker)"
check "Docker in WSL: its address" "DOCKER_HOST=tcp://192.0.2.7:2375" "$(cat "$GITHUB_ENV")"
check "Docker in WSL: closed to containers, then started" "iptables dockerd " \
	"$(sed -n 's/.*\(iptables\) -I INPUT -i docker0 -p tcp --dport 2375 -j DROP$/\1/p; s/.*-- \(dockerd\) .*/\1/p' "$CALLS" | tr '\n' ' ')"
CALLS="$WORK/calls-no-rule"
: >"$CALLS"
has "Docker in WSL: no rule" '^status 1$' "$(NO_RULE=1 call_to_end windows.sh start_docker)"
check "Docker in WSL: no rule, no Docker" 0 "$(grep -c -- '-- dockerd' "$CALLS" || true)"

# --- a pull that is tried again ---------------------------------------------------------
# Podman's program, whose first $BAD tries to make a machine fail with $WHY
stand_in podman <<'SH'
#!/bin/sh
[ "$1 $2" = "machine init" ] || { echo "podman $*"; exit 0; }
echo "$*" >>"$CALLS"
[ "$(wc -l <"$CALLS")" -gt "$BAD" ] || { echo "Error: $WHY" >&2; exit 125; }
SH
# What the scripts need until then: downloads that are good, and a zip with the program
stand_in sudo </dev/null
stand_in curl </dev/null
stand_in sha256sum </dev/null
# shellcheck disable=SC2016 # for the stand-in
stand_in cygpath <<<'for last; do :; done; echo "$last"'
# shellcheck disable=SC2016 # for the stand-in
stand_in unzip <<<': >"$4/podman.exe"'
CALLS="$WORK/calls-pulled"
export BAD GITHUB_PATH="$WORK/github-path"
timed_out='failed to pull quay.io/podman/machine-os@sha256:30e1: pulling source image: writing blob: happened during read: read tcp 192.0.2.2:49233->192.0.2.3:443: read: operation timed out'
# inits NAME SCRIPT BAD WHY CALLS STATUS — starts a script's Podman: how often it makes a
# machine, and the status. Leaves in $said what was said.
inits() {
	: >"$CALLS"
	said=$(BAD=$3 WHY=$4 call "$2" start_podman)
	check "$2, $1: tries" "$5" "$(wc -l <"$CALLS" | tr -d ' ')"
	has "$2, $1" "^status $6\$" "$said"
	check "$2, $1: each second try is told" "$(($5 - 1))" "$(grep -c '^::warning title=Pulled again' <<<"$said" || true)"
	check "$2, $1: each failure is printed" "$(($3 < $5 ? $3 : $5))" "$(grep -c '^Error: ' <<<"$said" || true)"
}
for script in macos.sh windows.sh; do
	inits "a good pull" "$script" 0 "" 1 0
	check "$script: the machine is the pinned one" 1 "$(grep -cE -- '--image docker://quay.io/podman/machine-os@sha256:[0-9a-f]{64}( |$)' "$CALLS")"
	inits "a pull that times out" "$script" 1 "$timed_out" 2 0
	has "$script: then the machine starts" '^podman machine start' "$said"
	inits "three bad pulls" "$script" 9 "$timed_out" 3 125
	inits "another error" "$script" 9 "vm already exists" 1 125
done
# pulls SECONDS COMMAND… — `pulled` by itself
pulls() {
	: >"$CALLS"
	BAD=9 WHY=$timed_out call macos.sh pulled "$@"
}
has "no time left: a failure" '^status 125$' "$(pulls 5 podman machine init)"
check "no time left: one try" 1 "$(wc -l <"$CALLS" | tr -d ' ')"
# shellcheck disable=SC2016 # for the inner shell
has "a try knows what is left" '^(99|100) left$' "$(pulls 100 eval 'echo "$LEFT left"')"
rm "$WORK/bin/sha256sum" "$WORK/bin/cygpath" "$WORK/bin/unzip"
stand_in curl <<'SH'
#!/bin/sh
echo '{"stable": [{"version": "99.0.0"}, {"version": "2.2.34"}]}'
SH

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

said=$(GITHUB_STEP_SUMMARY="$WORK/summary" call pins.sh tell_newer)
has "newer pins: no failure" '^status 0$' "$said"
has "newer pins: a notice with each" '^::notice title=Newer pins are there::newer: alpine:3.23: .*; newer: Composer: .*Releasing' "$said"
check "newer pins: one notice" 1 "$(grep -c '^::' <<<"$said")"
check "newer pins: all in the summary" 9 "$(grep -c '^newer: ' "$WORK/summary")"
# newest BODY… — `tell_newer` with a `newer` that runs BODY.
newest() {
	# shellcheck disable=SC2016 # for the inner shell
	GITHUB_STEP_SUMMARY="$WORK/no-summary" bash -c '. "$1"; eval "newer() { $2; }"; tell_newer' \
		pins.sh "$(functions_of pins.sh)" "$1" 2>&1 && echo "status 0" || echo "status $?"
}
check "no newer pins" "every pin is the newest|status 0" "$(newest : | paste -sd '|' -)"
check "no newer pins: no summary" no "$([ -e "$WORK/no-summary" ] && echo yes || echo no)"
check "upstream does not answer: a failure" "status 1" "$(newest 'return 1')"

# --- second-try.sh ----------------------------------------------------------------------
all='{"newer": ["pins"], "disk": ["docker", "podman"], "macos": ["docker", "podman"]}'
# again DONE [COMMAND] — what second-try.sh says for these outputs of a try of $all.
again() {
	ALL=$all DONE=$1 "$ROOT/tests/support/second-try.sh" "${2:-left}" 2>&1 && echo "status 0" || echo "status $?"
}
check "all succeeded: nothing again, no warning" 'jobs={}|status 0' \
	"$(again '{"newer-pins": "true", "disk-docker": "true", "disk-podman": "true", "macos-docker": "true", "macos-podman": "true"}' | paste -sd '|' -)"
said=$(again '{"newer-pins": "true", "disk-docker": "true", "macos-docker": "true", "macos-podman": "true"}')
has "one of a matrix: only that one" '^jobs=\{"disk":\["podman"\]\}$' "$said"
has "one of a matrix: told" '^::warning title=Second try::disk \(podman\) did not succeed' "$said"
check "one of a matrix: one warning" 1 "$(grep -c '^::warning' <<<"$said")"
for none in '{}' null '{"disk-docker": "", "macos-docker": "false"}'; do
	said=$(again "$none")
	has "no success in $none: all" "^jobs=$(jq -c . <<<"$all" | sed 's/[][{}]/\\&/g')\$" "$said"
	check "no success in $none: each is told" 5 "$(grep -c '^::warning' <<<"$said")"
done
check "outputs that are no JSON: a failure, no list" "no" \
	"$(again 'x' | grep -qE '^(jobs=|status 0)' && echo yes || echo no)"
has "no outputs at all: a failure" '^status [1-9]' "$(again '')"

said=$(again '{"newer-pins": "true", "disk-docker": "true", "macos-docker": "true", "macos-podman": "true"}' result)
has "result: one failed twice" '^status 1$' "$said"
check "result: it is named" '::error title=Failed twice::disk (podman) did not succeed: its log under "Second try" tells why' \
	"$(grep '^::' <<<"$said")"
check "result: all of the second try succeeded" "status 0" "$(all='{"disk": ["podman"]}' again '{"disk-podman": "true"}' result)"
for none in '{}' null; do
	check "result: no second try was needed, outputs $none" "status 0" "$(all='{}' again "$none" result)"
	has "result: the second try said nothing, outputs $none" '^status 1$' "$(all='{"disk": ["podman"]}' again "$none" result)"
done
# `decide` failed, or its output has another name
for list in '' null '""' x; do
	has "result: no list of jobs but '$list': a failure" '^status [1-9]' "$(all=$list again '{}' result)"
done
has "second-try.sh wants a command" '^status 2$' "$(again '{}' nothing)"

# --- the workflows ----------------------------------------------------------------------
check "no workflow writes issues" "" "$(grep -nE 'issues: *write|write-all|gh issue' "$WORKFLOWS"/*.yml || true)"
check "the scheduled workflows only read" "" \
	"$(grep -nE '^ *[a-z-]+: *write|secrets|github\.token|GITHUB_TOKEN' "$WORKFLOWS"/{container-pins,container-pins-try,qa-pins,cancelled-is-failed}.yml || true)"
# found PATTERN [FILE…] — prints the lines of the workflows (or stdin) that match; also says
# if it could not look, which is not "none".
found() {
	local status=0
	(cd "$WORKFLOWS" || exit 2; grep -nE -- "$@") || status=$?
	[ "$status" -le 1 ] || echo "it could not look: $status"
}
# Nothing may hide a failure but `continue-on-error` of a job in the first try
hidden=$(cd "$WORKFLOWS" && sed 's/\${{[^}]*}}//g' "${SCHEDULED[@]}" | found '\|\||set \+e|exit 0|(;|&&) *(true|:)( |$)')
check "no command hides a failure" "" "$hidden"
check "no step may fail" "" "$(found '^     .*continue-on-error' "${SCHEDULED[@]}")"
check "no job may fail outside the tries" "" \
	"$(found 'continue-on-error' container-pins.yml cancelled-is-failed.yml)"
# steps_when WORKFLOW… — prints the conditions of the steps, each once.
steps_when() {
	(cd "$WORKFLOWS" && sed -nE 's/^ {6,}(- )?if: *//p' "$@" | LC_ALL=C sort -u)
}
# A step that is skipped is no failure: these run it after another one failed, or skip it
# where it has nothing to do
# shellcheck disable=SC2016 # GitHub's expressions
check "the conditions of steps are the known ones" '${{ !cancelled() && steps.start.outcome == '"'success'"' && matrix.engine == '"'docker'"' }}
${{ !cancelled() && steps.start.outcome == '"'success'"' }}
${{ !cancelled() }}
failure()' "$(steps_when container-pins-try.yml)"
check "no other step has a condition" "" "$(steps_when container-pins.yml qa-pins.yml cancelled-is-failed.yml)"
# when WORKFLOW JOB — prints the condition of a job.
when() {
	job_of "$1" "$2" | sed -n 's/^    if: //p'
}
# line NAME LINE TEXT — fails unless TEXT has exactly this line, once.
line() {
	check "$1: $2" 1 "$(grep -cxF -- "$2" <<<"$3" || true)"
}
# shellcheck disable=SC2016 # GitHub's expressions
{
	for job in "container-pins.yml decide" "container-pins.yml result"; do
		# shellcheck disable=SC2086 # the workflow and its job
		check "$job: always, but for a run that was cancelled" '${{ !cancelled() }}' "$(when $job)"
	done
	check "container pins: a second try of what is left" \
		"\${{ !cancelled() && needs.decide.result == 'success' && needs.decide.outputs.jobs != '' && needs.decide.outputs.jobs != '{}' }}" \
		"$(when container-pins.yml second)"
	check "QA pins: a second try without a success" \
		"\${{ !cancelled() && needs.first.outputs.succeeded != 'true' }}" "$(when qa-pins.yml second)"
	text=$(job_of container-pins.yml decide)
	line decide '      jobs: ${{ steps.left.outputs.jobs }}' "$text"
	line decide '      - id: left' "$text"
	line decide '        run: tests/support/second-try.sh left >> "$GITHUB_OUTPUT"' "$text"
	line decide '          ALL: *all' "$text"
	line decide '          DONE: ${{ toJSON(needs.first.outputs) }}' "$text"
	text=$(job_of container-pins.yml second)
	line second '      jobs: ${{ needs.decide.outputs.jobs }}' "$text"
	line second '      last: true' "$text"
	check "only the second try is the last" 1 "$(grep -c 'last:' "$WORKFLOWS/container-pins.yml")"
	text=$(job_of container-pins.yml result)
	line result '    needs: [decide, second]' "$text"
	line result '        run: tests/support/second-try.sh result' "$text"
	line result '          ALL: ${{ needs.decide.outputs.jobs }}' "$text"
	line result '          DONE: ${{ toJSON(needs.second.outputs) }}' "$text"
	text=$(job_of qa-pins.yml first)
	line "QA pins" '    continue-on-error: true' "$text"
	line "QA pins" '      succeeded: ${{ steps.done.outputs.succeeded }}' "$text"
	line "QA pins" '        run: bash tests/e2e/sites/qa/pin-watch.sh' "$text"
	check "QA pins: the last step says that it succeeded" \
		'        run: echo "succeeded=true" >> "$GITHUB_OUTPUT"' "$(tail -1 <<<"$text")"
	check "QA pins: no step has a condition" "" "$(grep '^        if:' <<<"$text" || true)"
	text=$(job_of qa-pins.yml second)
	line "QA pins, second" '    steps: *steps' "$text"
	check "QA pins, second: a failure counts" "" "$(grep 'continue-on-error' <<<"$text" || true)"
	text=$(job_of cancelled-is-failed.yml tell)
	check "a cancelled run of this repository is told" \
		"\${{ github.event.workflow_run.head_repository.full_name == github.repository && (github.event.workflow_run.conclusion == 'cancelled' || github.event.workflow_run.conclusion == 'timed_out') }}" \
		"$(when cancelled-is-failed.yml tell)"
	check "a cancelled run: of any branch" "" "$(grep -n 'branches' "$WORKFLOWS/cancelled-is-failed.yml" || true)"
	line "a cancelled run" '          exit 1' "$text"
	line "a cancelled run" '    types: [completed]' "$(cat "$WORKFLOWS/cancelled-is-failed.yml")"
	line "a cancelled run: no rights" 'permissions: {}' "$(cat "$WORKFLOWS/cancelled-is-failed.yml")"
	check "a cancelled run: nothing of the event in the script" "" \
		"$(sed -n '/^        run: |$/,/^        env:$/p' <<<"$text" | grep -F '${{' || true)"
}
check "CI: its last job waits for each other one" "$(jobs_of ci.yml | sed '/^ci$/d' | sort)" \
	"$(job_of ci.yml ci | sed -n 's/^    needs: \[\(.*\)\]$/\1/p' | sed 's/, */\n/g' | sort)"
check "CI: its last job looks at the result of each" "$(jobs_of ci.yml | sed '/^ci$/d' | sort)" \
	"$(job_of ci.yml ci | grep -oE "needs\.[a-z0-9-]+\.result != 'success'" | cut -d. -f2 | sort)"
check "each workflow with a schedule is told when it is cancelled" \
	"$(grep -lE '^  schedule:' "$WORKFLOWS"/*.yml | xargs sed -n 's/^name: //p' | sort)" \
	"$(sed -n 's/^    workflows: \[\(.*\)\]$/\1/p' "$WORKFLOWS/cancelled-is-failed.yml" | sed 's/, */\n/g' | sort)"
# What the caller lists, and what a job can say: with an entry in only one of them, a job
# would always, or never, get its second try. As `job entry`
all=$(sed -n '/jobs: &all >-$/,/^        }$/p' "$WORKFLOWS/container-pins.yml" | sed 1d)
listed=$(jq -r 'to_entries[] | "\(.key) \(.value[])"' <<<"$all" | sort)
check "there are jobs" yes "$([ "$(wc -l <<<"$listed")" -gt 4 ] && echo yes || echo "$listed")"
# shellcheck disable=SC2001,SC2016 # two groups; GitHub's expressions
check "each job and entry has an output, which is its own" \
	"$(sed 's/\(.*\) \(.*\)/\1-\2: ${{ jobs.\1.outputs.\2 }}/' <<<"$listed")" \
	"$(sed '/^permissions:$/,$d; 1,/^    outputs:$/d; /^$/d' "$TRY" | paste -d ' ' - - | sed 's/^ *//;s/ *value://' | sort)"
check "each job of the try is listed" "$(jq -r 'keys[]' <<<"$all" | sort)" "$(jobs_of container-pins-try.yml | sort)"
for job in $(jobs_of container-pins-try.yml); do
	text=$(job_of container-pins-try.yml "$job")
	# shellcheck disable=SC2016 # GitHub's expressions
	{
		line "$job" "    if: \${{ !cancelled() && contains(inputs.jobs, '\"$job\"') }}" "$text"
		line "$job" '    continue-on-error: ${{ !inputs.last }}' "$text"
		entry=pins
		if [ "$job" != newer ]; then
			key=$(sed -n '/^      matrix:$/{n;s/^ *\([a-z]*\): .*/\1/p;}' <<<"$text")
			line "$job" "        $key: \${{ fromJSON(inputs.jobs).$job }}" "$text"
			entry="\${{ matrix.$key }}"
		fi
		check "$job: its last step says that this entry succeeded" \
			"        run: echo \"$entry=true\" >> \"\$GITHUB_OUTPUT\"" "$(tail -1 <<<"$text")"
	}
	check "$job: it can say so for each entry" "$(sed -n "s/^$job //p" <<<"$listed" | sort)" \
		"$(sed -n 's/^      \([A-Za-z0-9_-]*\): \${{ steps\.done\.outputs\.\1 }}$/\1/p' <<<"$text" | sort)"
	check "$job: that step has no condition" "" "$(sed -n '/- name: Succeeded$/,$p' <<<"$text" | grep 'if:' || true)"
done

echo "self-test: $PASSED passed, $FAILED failed"
[ "$FAILED" = 0 ]
