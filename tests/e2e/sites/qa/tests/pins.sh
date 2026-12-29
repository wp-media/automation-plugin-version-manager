# shellcheck shell=sh
#
# pins.sh — offline tests of the QA mirror's pinned downloads: apvm-qa.sh's fetch and
# check-pins, what pin-watch.sh tells. Sourced by self-test.sh, whose WORK, HERE
# and assertion helpers (eq, truth, falsity, fail) it uses; entry point: pins.
#
# A stub curl logs its arguments, serves $STUB_FILES/<the URL's last part> or fails like
# a network error (exit 7), and hands file:// URLs to the real curl. With CURL_NODATA set,
# it exits 0 writing nothing (`missing`) or an empty file (`empty`).

APVM_QA="$HERE/../apvm-qa.sh"
PIN_WATCH="$HERE/../pin-watch.sh"

# sha FILE BITS — prints FILE's SHA-BITS hex digest (BITS: 256 or 512).
sha() { "sha${2}sum" <"$1" | cut -d' ' -f1; }

# zeros N DIGIT — prints N copies of DIGIT (a well-formed fake hex digest).
zeros() { printf "%0${1}d" 0 | tr 0 "$2"; }

# has TEXT NEEDLE — true when TEXT contains NEEDLE.
has() {
	case $1 in *"$2"*) return 0 ;; esac
	return 1
}

# make_stubs — writes the stub curl into $WORK/bin and the files curl serves.
make_stubs() {
	mkdir -p "$WORK/bin" "$WORK/files"
	cat >"$WORK/bin/curl" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >>"$CURL_LOG"
for url; do :; done
case $url in file://*) exec "$REAL_CURL" "$@" ;; esac
dest=
while [ $# -gt 0 ]; do
	case $1 in -o) dest=$2 && shift ;; esac
	shift
done
case ${CURL_NODATA:-} in
missing) exit 0 ;;
empty) : >"$dest" && exit 0 ;;
esac
[ -f "$STUB_FILES/${url##*/}" ] || { echo "stub curl: cannot reach $url" >&2; exit 7; }
cp "$STUB_FILES/${url##*/}" "$dest"
STUB
	chmod +x "$WORK/bin/curl"
	printf 'core\n' >"$WORK/files/wordpress-7.2.zip"
	printf 'alpha\n' >"$WORK/files/alpha.1.0.zip"
	printf 'phar\n' >"$WORK/files/wp-cli-9.9.9.phar"
	# Computed once: tests move served files away to simulate a failed download.
	H_CORE=sha256:$(sha "$WORK/files/wordpress-7.2.zip" 256)
	H_ALPHA=sha256:$(sha "$WORK/files/alpha.1.0.zip" 256)
	H_PHAR=$(sha "$WORK/files/wp-cli-9.9.9.phar" 512)
	REAL_CURL=$(command -v curl)
	CURL_NODATA=''
	# Hash tools that fail (after printing a well-formed digest), or succeed printing nothing.
	mkdir -p "$WORK/hash-fails" "$WORK/hash-empty" "$WORK/hash-short"
	for _bits in 256 512; do
		printf '#!/bin/sh\necho "%s  -"\nexit 1\n' "$(zeros $((_bits / 4)) 0)" >"$WORK/hash-fails/sha${_bits}sum"
		printf '#!/bin/sh\nexit 0\n' >"$WORK/hash-empty/sha${_bits}sum"
	done
	chmod +x "$WORK"/hash-fails/* "$WORK"/hash-empty/*
}

# write_fixtures [ALPHA_PIN] — the fixture lock (core, a shipped plugin, a zip, a git row)
# and Dockerfile; every pin matches the served file unless ALPHA_PIN replaces alpha's.
write_fixtures() {
	_alpha=${1:-$H_ALPHA}
	{
		echo '# comment'
		echo "core    wordpress  7.2    -         https://example.test/wordpress-7.2.zip  $H_CORE"
		echo 'plugin  akismet    5.7.2  inactive  core                                    -'
		echo "plugin  alpha      1.0    active    https://example.test/alpha.1.0.zip      $_alpha"
		echo "plugin  helper     1.2.0  active    git:HELPER_REPO:v1.2.0                  tree-sha256:$(zeros 64 0)"
	} >"$WORK/lock"
	printf '%s\n' 'FROM scratch' 'ARG WP_CLI_VERSION=9.9.9' \
		"ARG WP_CLI_SHA512=$H_PHAR" >"$WORK/Dockerfile"
}

# run_cmd CMD… — runs CMD with the stubs first in PATH; sets R_RC, R_OUT and R_ERR.
run_cmd() {
	: >"$WORK/curl.log"
	REAL_CURL=$REAL_CURL PATH="$WORK/bin:$PATH" STUB_FILES="$WORK/files" \
		CURL_NODATA=$CURL_NODATA CURL_LOG="$WORK/curl.log" "$@" >"$WORK/out" 2>"$WORK/err"
	R_RC=$?
	R_OUT=$(cat "$WORK/out")
	R_ERR=$(cat "$WORK/err")
}

# run_lib_in DIR FUNCTION ARG… — calls one apvm-qa.sh function (sourced, APVM_QA_LIB=1),
# DIR (fake hash tools; empty: none) first in PATH.
run_lib_in() {
	_dir=$1
	shift
	# shellcheck disable=SC2016 # $1 expands in the inner bash
	run_cmd env PATH="${_dir:+$_dir:}$WORK/bin:$PATH" APVM_QA_LIB=1 bash -c '. "$1"; shift; "$@"' _ "$APVM_QA" "$@"
}

# run_lib FUNCTION ARG… — run_lib_in with the real hash tools.
run_lib() { run_lib_in '' "$@"; }

# check_pins_run [DIR] — runs check-pins on the fixtures, DIR (fake hash tools) first in
# PATH when given.
check_pins_run() {
	run_cmd env PATH="${1:+$1:}$WORK/bin:$PATH" bash "$APVM_QA" check-pins "$WORK/lock" "$WORK/Dockerfile"
}

# curl_limits NAME — prints apvm-qa.sh's curl limit array NAME, space-separated.
curl_limits() {
	# shellcheck disable=SC2016 # expands in the inner bash
	APVM_QA_LIB=1 bash -c '. "$1"; declare -n a=$2; printf "%s\n" "${a[*]}"' _ "$APVM_QA" "$1"
}

# limit_of LIMITS FLAG — prints the value after FLAG in LIMITS (space-separated).
limit_of() {
	# shellcheck disable=SC2086 # split on purpose
	set -- "$2" $1
	_flag=$1
	shift
	while [ $# -gt 1 ]; do
		[ "$1" != "$_flag" ] || {
			echo "$2"
			return
		}
		shift
	done
}

# fetch_tests — fetch_pinned's match, mismatch, failed download and refused pins; the
# pure helpers.
fetch_tests() {
	printf 'data\n' >"$WORK/src"
	_good=sha256:$(sha "$WORK/src" 256)
	_bad=sha256:$(zeros 64 1)
	run_lib fetch_pinned "file://$WORK/src" "$_good" "$WORK/dest"
	eq 'fetch_pinned match: exit' "$R_RC" 0
	truth 'fetch_pinned match: written' cmp -s "$WORK/src" "$WORK/dest"
	falsity 'fetch_pinned match: no .part left' test -e "$WORK/dest.part"
	rm -f "$WORK/dest"
	run_lib fetch_pinned "file://$WORK/src" "$_bad" "$WORK/dest"
	eq 'fetch_pinned mismatch: exit' "$R_RC" 1
	eq 'fetch_pinned mismatch: URL and both digests' "$R_ERR" "apvm-qa: pin mismatch for file://$WORK/src
apvm-qa:   expected: $_bad
apvm-qa:   actual:   $_good"
	falsity 'fetch_pinned mismatch: dest not written' test -e "$WORK/dest"
	falsity 'fetch_pinned mismatch: no .part left' test -e "$WORK/dest.part"
	run_lib fetch_pinned "file://$WORK/src" "sha512:$(zeros 128 1)" "$WORK/dest"
	truth 'fetch_pinned sha512 mismatch: the sha512 digest' has "$R_ERR" "actual:   sha512:$(sha "$WORK/src" 512)"
	run_lib fetch_pinned https://example.test/absent.zip "$_good" "$WORK/dest"
	eq 'fetch_pinned download failure: exit' "$R_RC" 1
	truth 'fetch_pinned download failure: message' has "$R_ERR" 'apvm-qa: download failed: https://example.test/absent.zip'
	falsity 'fetch_pinned download failure: dest not written' test -e "$WORK/dest"
	falsity 'fetch_pinned download failure: no .part left' test -e "$WORK/dest.part"
	for CURL_NODATA in missing empty; do
		run_lib fetch_pinned https://example.test/alpha.1.0.zip "$H_ALPHA" "$WORK/dest"
		truth "fetch_pinned curl exit 0, $CURL_NODATA file: download failed" has "$R_RC:$R_ERR" '1:apvm-qa: download failed: https://example.test/alpha.1.0.zip'
		falsity "fetch_pinned curl exit 0, $CURL_NODATA file: dest not written" test -e "$WORK/dest"
		falsity "fetch_pinned curl exit 0, $CURL_NODATA file: no .part left" test -e "$WORK/dest.part"
	done
	CURL_NODATA=''
	run_lib fetch_pinned "file://$WORK/src" "sha256:$(zeros 63 0)" "$WORK/dest"
	truth 'fetch_pinned refuses a short pin' has "$R_RC:$R_ERR" '1:apvm-qa: bad pin'
	run_lib fetch_pinned "file://$WORK/src" "sha1:$(zeros 40 0)" "$WORK/dest"
	truth 'fetch_pinned refuses another algorithm' has "$R_RC:$R_ERR" '1:apvm-qa: bad pin'
	falsity 'fetch_pinned refused pin: dest not written' test -e "$WORK/dest"
	run_lib fetch_zip "file://$WORK/src" "sha512:$(zeros 128 1)" "$WORK/dest"
	truth 'fetch_zip refuses a sha512 pin' has "$R_RC:$R_ERR" '1:apvm-qa: a zip needs a sha256: checksum'
	run_lib_in "$WORK/hash-fails" fetch_pinned "file://$WORK/src" "$_good" "$WORK/dest"
	truth 'fetch_pinned failing hash tool: refused' has "$R_RC:$R_ERR" "1:apvm-qa: cannot hash file://$WORK/src (sha256sum failed)"
	falsity 'fetch_pinned failing hash tool: dest not written' test -e "$WORK/dest"
	falsity 'fetch_pinned failing hash tool: no .part left' test -e "$WORK/dest.part"
	run_lib fetch_pinned https://example.test/alpha.1.0.zip "$H_ALPHA" "$WORK/dest"
	truth 'fetch_pinned passes the build curl limits' has "$(cat "$WORK/curl.log")" "$(curl_limits BUILD_CURL_LIMITS)"
	rm -f "$WORK/dest"
	run_lib digest_of sha256:x "$WORK/src"
	eq 'digest_of' "$R_OUT" "$_good"
	run_lib_in "$WORK/hash-fails" digest_of sha256:x "$WORK/src"
	eq 'digest_of failing tool: status 1, no output' "$R_RC:$R_OUT" 1:
	run_lib_in "$WORK/hash-empty" digest_of sha256:x "$WORK/src"
	eq 'digest_of empty digest: status 1, no output' "$R_RC:$R_OUT" 1:
	printf '#!/bin/sh\necho abc\n' >"$WORK/hash-short/sha256sum"
	chmod +x "$WORK/hash-short/sha256sum"
	run_lib_in "$WORK/hash-short" digest_of sha256:x "$WORK/src"
	eq 'digest_of digest of the wrong length: status 1' "$R_RC:$R_OUT" 1:
	run_lib digest_of md5:x "$WORK/src"
	eq 'digest_of another algorithm: status 1' "$R_RC:$R_OUT" 1:
	run_lib wp_cli_pin 2.12.0 "$(zeros 128 0)"
	eq 'wp_cli_pin' "$R_OUT" "https://github.com/wp-cli/wp-cli/releases/download/v2.12.0/wp-cli-2.12.0.phar sha512:$(zeros 128 0)"
	run_lib wp_cli_pin 2.12 "$(zeros 128 0)"
	eq 'wp_cli_pin refuses a bad version' "$R_RC" 1
	run_lib wp_cli_pin 2.12.0 "$(zeros 64 0)"
	eq 'wp_cli_pin refuses a short SHA-512' "$R_RC" 1
}

# check_pins_tests — check-pins' result lines and exit codes on the fixtures, and the
# real plugins.lock and Dockerfile parsed (no download).
check_pins_tests() {
	write_fixtures
	check_pins_run
	eq 'check-pins all match' "$R_RC:$R_OUT" "0:ok        wordpress https://example.test/wordpress-7.2.zip
ok        alpha https://example.test/alpha.1.0.zip
skip      helper (git source: its repository is a build ARG)
ok        wp-cli https://github.com/wp-cli/wp-cli/releases/download/v9.9.9/wp-cli-9.9.9.phar
check-pins: 0 mismatched, 0 failed to download"
	_bad=sha256:$(zeros 64 2)
	write_fixtures "$_bad"
	check_pins_run
	eq 'check-pins mismatch: exit' "$R_RC" 2
	truth 'check-pins mismatch: URL and both digests, then the next pin' has "$R_OUT" "MISMATCH  alpha https://example.test/alpha.1.0.zip
  expected: $_bad
  actual:   $H_ALPHA
skip      helper"
	mv "$WORK/files/wordpress-7.2.zip" "$WORK/core.zip"
	check_pins_run
	eq 'check-pins mismatch and failed download: the mismatch wins' "$R_RC" 2
	truth 'check-pins mismatch and failed download: both listed' has "$R_OUT" 'check-pins: 1 mismatched, 1 failed to download'
	write_fixtures
	check_pins_run
	eq 'check-pins failed download only: exit' "$R_RC" 3
	truth 'check-pins failed download: line' has "$R_OUT" 'FAILED    wordpress https://example.test/wordpress-7.2.zip (download failed, curl exit 7)'
	truth 'check-pins failed download: summary' has "$R_OUT" 'check-pins: 0 mismatched, 1 failed to download'
	falsity 'check-pins failed download: no MISMATCH' has "$R_OUT" MISMATCH
	write_fixtures "sha256:$(zeros 64 2)"
	for CURL_NODATA in missing empty; do
		check_pins_run
		eq "check-pins curl exit 0, $CURL_NODATA file: a failed download, never cannot-hash or MISMATCH" "$R_RC:$(printf '%s\n' "$R_OUT" | grep -c '^FAILED .*(download failed, curl exit 0 without data)$')" 3:3
	done
	CURL_NODATA=''
	mv "$WORK/core.zip" "$WORK/files/wordpress-7.2.zip"
	printf 'plugin  bad  1.0  active  https://example.test/x.zip\n' >>"$WORK/lock"
	check_pins_run
	truth 'check-pins refuses a malformed row' has "$R_RC:$R_ERR" '1:apvm-qa: lock row needs 6 columns'
	write_fixtures
	printf 'plugin  bad  1.0  active  https://example.test/x.zip  tree-sha256:%s\n' "$(zeros 64 0)" >>"$WORK/lock"
	check_pins_run
	truth 'check-pins refuses a zip without a sha256 pin' has "$R_RC:$R_ERR" '1:apvm-qa: a zip needs a sha256: checksum'
	write_fixtures
	printf 'ARG WP_CLI_VERSION=9.9.8\n' >>"$WORK/Dockerfile"
	check_pins_run
	truth 'check-pins refuses a repeated ARG' has "$R_RC:$R_ERR" "1:apvm-qa: $WORK/Dockerfile needs exactly one 'ARG WP_CLI_VERSION=<value>' line"
	printf 'FROM scratch\n' >"$WORK/Dockerfile"
	check_pins_run
	truth 'check-pins refuses a missing ARG' has "$R_RC:$R_ERR" "1:apvm-qa: $WORK/Dockerfile needs exactly one 'ARG WP_CLI_VERSION=<value>' line"
	write_fixtures
	sed 's/^ARG WP_CLI_VERSION=.*/ARG WP_CLI_VERSION=9.9/' "$WORK/Dockerfile" >"$WORK/D" && mv "$WORK/D" "$WORK/Dockerfile"
	check_pins_run
	eq 'check-pins bad WP-CLI version: an error, nothing downloaded' "$R_RC:$R_OUT:$(cat "$WORK/curl.log")" '1::'
	truth 'check-pins bad WP-CLI version: message' has "$R_ERR" "apvm-qa: bad WP-CLI version '9.9'"
	write_fixtures
	sed 's/^ARG WP_CLI_SHA512=.*/ARG WP_CLI_SHA512=ABC/' "$WORK/Dockerfile" >"$WORK/D" && mv "$WORK/D" "$WORK/Dockerfile"
	check_pins_run
	eq 'check-pins bad WP-CLI SHA-512: an error, nothing downloaded' "$R_RC:$R_OUT:$(cat "$WORK/curl.log")" '1::'
	truth 'check-pins bad WP-CLI SHA-512: message' has "$R_ERR" "apvm-qa: bad WP-CLI SHA-512 'ABC'"
	write_fixtures
	check_pins_run "$WORK/hash-fails"
	eq 'check-pins failing hash tool: exit 1' "$R_RC" 1
	truth 'check-pins failing hash tool: ERROR line' has "$R_OUT" 'ERROR     wordpress https://example.test/wordpress-7.2.zip (cannot hash it: sha256sum failed)'
	falsity 'check-pins failing hash tool: never a MISMATCH' has "$R_OUT" MISMATCH
	truth 'check-pins failing hash tool: message' has "$R_ERR" 'apvm-qa: 3 pin(s) could not be hashed'
	check_pins_run "$WORK/hash-empty"
	eq 'check-pins empty digest: exit 1' "$R_RC" 1
	falsity 'check-pins empty digest: never a MISMATCH' has "$R_OUT" MISMATCH
	check_pins_run
	_limits=$(curl_limits CHECK_CURL_LIMITS)
	eq 'check-pins passes its curl limits on every download' "$(grep -c -F -- "$_limits" "$WORK/curl.log")" 3
	run_cmd bash "$APVM_QA" check-pins "$WORK/lock"
	truth 'check-pins refuses one argument' has "$R_RC:$R_ERR" '1:apvm-qa: usage: apvm-qa check-pins'
	run_cmd bash "$APVM_QA" check-pins "$WORK/absent" "$WORK/Dockerfile"
	truth 'check-pins refuses a missing lock' has "$R_RC:$R_ERR" "1:apvm-qa: missing lock $WORK/absent"
	run_lib pins_of "$HERE/../plugins.lock" "$HERE/../Dockerfile"
	_rows=$(sed 's/#.*//' "$HERE/../plugins.lock" | grep -c ' https://')
	eq 'pins_of plugins.lock: every https row and WP-CLI' "$(printf '%s\n' "$R_OUT" | grep -c ' https://')" $((_rows + 1))
	truth 'pins_of plugins.lock: WP-CLI from the Dockerfile' has "$R_OUT" 'wp-cli https://github.com/wp-cli/wp-cli/releases/download/'
}

# dockerfile_tests — the QA and target images carry the same WP-CLI pin (check-pins reads
# only the QA one).
dockerfile_tests() {
	for _arg in WP_CLI_VERSION WP_CLI_SHA512; do
		run_lib dockerfile_arg "$HERE/../Dockerfile" "$_arg"
		_qa=$R_RC:$R_OUT
		run_lib dockerfile_arg "$HERE/../../target/Dockerfile" "$_arg"
		eq "target/Dockerfile $_arg equals qa/Dockerfile's" "$R_RC:$R_OUT" "$_qa"
	done
}

# budget_tests — check-pins' curl limits keep a stall inside the time limit of the step
# `Check pins` of qa-pins.yml: per URL at most retry-max-time + max-time, for every pin of
# the real lock and WP-CLI, plus two minutes to spare. A clean exit 3 then always beats the
# limit.
budget_tests() {
	_limits=$(curl_limits CHECK_CURL_LIMITS)
	_retry=$(limit_of "$_limits" --retry-max-time)
	_max=$(limit_of "$_limits" --max-time)
	truth 'CHECK_CURL_LIMITS sets --retry-max-time and --max-time' test -n "$_retry" -a -n "$_max"
	_minutes=$(sed -n '/- name: Check pins$/,/run:/s/^ *timeout-minutes: *\([0-9][0-9]*\)$/\1/p' "$HERE/../../../../../.github/workflows/qa-pins.yml")
	run_lib pins_of "$HERE/../plugins.lock" "$HERE/../Dockerfile"
	_urls=$(printf '%s\n' "$R_OUT" | grep -c ' https://')
	truth "check-pins worst case ($_urls URLs x (${_retry:-?} + ${_max:-?}) s + 120 s) fits timeout-minutes ${_minutes:-?}" \
		test $((_urls * (${_retry:-0} + ${_max:-0}) + 120)) -le $((${_minutes:-0} * 60)) -a -n "$_minutes"
}

# pin_watch_case [ALPHA_PIN] — runs pin-watch.sh on the fixtures; sets R_* and R_SUMMARY.
pin_watch_case() {
	write_fixtures "${1:-}"
	: >"$WORK/summary"
	run_cmd env GITHUB_STEP_SUMMARY="$WORK/summary" bash "$PIN_WATCH" "$WORK/lock" "$WORK/Dockerfile"
	R_SUMMARY=$(cat "$WORK/summary")
}

# annotations — prints how many errors R_OUT shows at the top of a run.
annotations() { printf '%s\n' "$R_OUT" | grep -c '^::error '; }

# pin_watch_tests — what pin-watch.sh tells for each check-pins outcome.
pin_watch_tests() {
	_bad=sha256:$(zeros 64 3)
	pin_watch_case
	eq 'pin-watch clean: exit, no error' "$R_RC:$(annotations)" 0:0
	truth 'pin-watch clean: the report is in the summary' has "$R_SUMMARY" 'check-pins: 0 mismatched'
	pin_watch_case "$_bad"
	eq 'pin-watch mismatch: exit, one error' "$R_RC:$(annotations)" 2:1
	truth 'pin-watch mismatch: names it' has "$R_OUT" '::error title=A pinned download no longer matches upstream::alpha: '
	truth 'pin-watch mismatch: says what to do' has "$R_OUT" 'verify first, see tests/e2e/sites/qa/README.md, Re-pin'
	truth 'pin-watch mismatch: the log has the actual digest' has "$R_OUT" "actual:   $H_ALPHA"
	truth 'pin-watch mismatch: so has the summary' has "$R_SUMMARY" "actual:   $H_ALPHA"
	H_CORE_GOOD=$H_CORE
	H_CORE=$_bad
	pin_watch_case "$_bad"
	H_CORE=$H_CORE_GOOD
	truth 'pin-watch two mismatches: names both' has "$R_OUT" 'upstream::wordpress, alpha: '
	run_cmd env -u GITHUB_STEP_SUMMARY bash "$PIN_WATCH" "$WORK/lock" "$WORK/Dockerfile"
	eq 'pin-watch without a summary file: the same exit' "$R_RC:$R_ERR" 2:
	mv "$WORK/files/alpha.1.0.zip" "$WORK/alpha.zip"
	pin_watch_case
	eq 'pin-watch failed download: exit, one error' "$R_RC:$(annotations)" 3:1
	truth 'pin-watch failed download: says so' has "$R_OUT" '::error title=Pinned downloads failed::'
	mv "$WORK/alpha.zip" "$WORK/files/alpha.1.0.zip"
	printf 'FROM scratch\n' >"$WORK/Dockerfile.bad"
	run_cmd bash "$PIN_WATCH" "$WORK/lock" "$WORK/Dockerfile.bad"
	eq 'pin-watch check-pins error: exit, one error' "$R_RC:$(annotations)" 1:1
}

# pins — runs every pinned-download test (they need bash, which apvm-qa.sh requires).
pins() {
	if ! command -v bash >/dev/null 2>&1; then
		fail pins 'bash not found'
		return
	fi
	make_stubs
	fetch_tests
	check_pins_tests
	dockerfile_tests
	budget_tests
	pin_watch_tests
}
