#!/usr/bin/env bash
#
# pins.sh — watches what the build images are made of and what they cost
# (.github/workflows/container-pins.yml).
#
# Usage: pins.sh COMMAND
#   measure       Make the image of every PHP and compare download, peak and lasting use
#                 of the disk with what apvm tells before (crates/container/src/image/
#                 cost.rs): never more, and not less than half. Docker only, with the
#                 store that needs most. Changes the machine as ci.sh does: elsewhere
#                 than in GitHub Actions it wants APVM_E2E_THROWAWAY=1.
#   newer         Print a line `newer: …` for each pin that is behind: Alpine, PHP,
#                 Composer. Needs skopeo.
#   tell-newer    `newer`, and keep an issue in step with it.
#   tell-failed JOB…  Keep an issue in step with the jobs that failed; none: close it.
#
# The `tell` commands need gh, GH_TOKEN and GH_REPO, and a throwaway machine as `measure`
# does: a person's gh would write in that person's name. Nothing is ever pinned anew here: a
# person looks first (docs/plans/container-builds.md, P8.1).
#
# Environment: RUNNER_TEMP, APVM_E2E_CONTAINER (docker).
set -euo pipefail
shopt -s inherit_errexit

# shellcheck source=tests/e2e/container/lib.sh
. "$(dirname -- "$0")/lib.sh"
# shellcheck source=tests/support/issue.sh
. "$ROOT/tests/support/issue.sh"

# usage — prints this file's header comment.
usage() {
	awk 'NR > 2 && /^#/ { sub(/^# ?/, ""); print; next } NR > 2 { exit }' "$0"
}

# versions — prints the versions of PHP that apvm knows, as 7.4, lowest first.
versions() {
	sed -n 's/^ *Self::V\([0-9]*\)_\([0-9]*\) => "sha256:.*/\1.\2/p' "$SOURCES/php.rs"
}

# pin_of PHP — prints the digest that apvm has for a version of PHP.
pin_of() {
	sed -n "s/^ *Self::V${1/./_} => \"\(sha256:[0-9a-f]*\)\".*/\1/p" "$SOURCES/php.rs"
}

# received — prints how many bytes came in from the network since the machine started.
received() {
	local interface
	interface=$(ip -o route show default | awk '{ print $5; exit }')
	cat "/sys/class/net/$interface/statistics/rx_bytes"
}

# free_bytes — prints how many bytes are free on the disk of the engine and of TMPDIR, where
# apvm keeps a file for a moment. Only ext4, the runner's, counts at once: with btrfs the
# peak is wrong here (F38).
free_bytes() {
	echo $(($(stat -f -c '%f * %S' "$STATE")))
}

# watch_peak FILE — writes to FILE, until it is stopped, the least number of free bytes.
watch_peak() {
	local free least
	least=$(free_bytes)
	while :; do
		free=$(free_bytes)
		if [ "$free" -lt "$least" ]; then
			least=$free
			echo "$least" >"$1.new"
			mv "$1.new" "$1"
		fi
		sleep 0.02
	done
}

# told WHAT TEXT — prints the bytes that apvm told for WHAT (download, peak, kept).
told() {
	sed -n "s/^Cost {.* $1: \([0-9]*\).*/\1/p" <<<"$2"
}

# What else the machine may receive while an image is made, in bytes: `received` counts all
# of it, and the same images took up to 2 MB more in one run than in another.
OTHERS=2000000

# judge PHP WHAT TOLD IS — prints a line of the report; fails if what is told is not true.
judge() {
	local verdict=ok
	[ "$4" -le "$3" ] || verdict="failed: more than told"
	[ $(($4 * 2)) -ge "$3" ] || verdict="failed: less than half of what is told"
	printf 'PHP %s %-8s told %7s, is %7s  %s\n' "$1" "$2" "$(mb "$3")" "$(mb "$4")" "$verdict"
	[ "$verdict" = ok ]
}

# measure_one PHP — makes one image and judges it. The first one has the base in it.
measure_one() {
	local said rx free used watcher bad=0 least="$STATE/least"
	rx=$(received)
	used=$(kept)
	sync
	free=$(free_bytes)
	echo "$free" >"$least"
	# What it says when it is stopped in the middle of something is of no interest
	watch_peak "$least" 2>/dev/null &
	watcher=$!
	said=$(APVM_E2E_PHP=$1 cargo test --locked -p apvm-container --test image_e2e -- \
		--ignored --exact one_maker --nocapture 2>&1) || {
		kill "$watcher"
		echo "$said" >&2
		fail "No image" "PHP $1 could not be made on $(uname -m)"
	}
	kill "$watcher"
	wait "$watcher" 2>/dev/null || true
	# An image that is there costs nothing, and apvm tells no cost
	grep -q '^Cost {' <<<"$said" || fail "Nothing was made" "PHP $1: $said"
	judge "$1" download "$(told download "$said")" $(($(received) - rx - OTHERS)) || bad=1
	judge "$1" peak "$(told peak "$said")" $((free - $(cat "$least"))) || bad=1
	judge "$1" kept "$(told kept "$said")" $(($(kept) - used)) || bad=1
	return "$bad"
}

# measure — see the usage. Not through ci.sh's mirror: what comes from this machine would
# not be counted.
measure() {
	local php bad=0
	only_throwaway
	[ "$ENGINE" = docker ] || fail "Docker only" "apvm's table is Docker's"
	mkdir -p "$STATE"
	set_docker '.features."containerd-snapshotter" = true'
	docker info --format '{{.Driver}} {{json .DriverStatus}}'
	# Compiled now, so that nothing of that is counted
	cargo test --locked -p apvm-container --test image_e2e --no-run
	for php in $(versions); do
		measure_one "$php" || bad=1
	done
	docker image ls
	df -hT "$STATE"
	[ "$bad" = 0 ] || fail "The told cost is not true" "$(uname -m): see the lines with 'failed'"
}

# digest_of IMAGE — prints the digest that Docker Hub has for a tag now.
digest_of() {
	timeout 60 skopeo inspect --raw "docker://docker.io/library/$1" >"$STATE/manifest" ||
		return 1
	echo "sha256:$(sha256sum <"$STATE/manifest" | cut -d' ' -f1)"
}

# compare_pin NAME PINNED NOW — prints a line `newer: …` if they differ.
compare_pin() {
	[ -n "$2" ] || fail "No pin" "of $1 in $SOURCES"
	[ "$2" = "$3" ] || echo "newer: $1: pinned $2, now $3"
}

# newer — see the usage.
newer() {
	local php now pinned base="$SOURCES/image/recipe/base.sh"
	mkdir -p "$STATE"
	pinned=$(grep -oEm1 'sha256:[0-9a-f]{64}' "$SOURCES/image/recipe.rs")
	now=$(digest_of alpine:3.23)
	compare_pin "alpine:3.23" "$pinned" "$now"
	for php in $(versions); do
		now=$(digest_of "php:$php-cli-alpine")
		compare_pin "php:$php-cli-alpine" "$(pin_of "$php")" "$now"
	done
	pinned=$(sed -n 's|.*getcomposer.org/download/\([0-9.]*\)/composer.phar.*|\1|p' "$base")
	now=$(curl -fsSL --retry 3 --max-time 60 https://getcomposer.org/versions | jq -er '.stable[0].version')
	compare_pin Composer "$pinned" "$now"
}

# essence BODY — prints the lines of an issue that make a difference.
essence() {
	grep -E '^(newer|failed): ' <<<"$1" || true
}

# newer_body LINES — the text of the issue about newer pins.
newer_body() {
	cat <<-BODY
		What apvm's build images are made of is pinned in \`crates/container/src/php.rs\`, \`crates/container/src/image/recipe.rs\` and \`crates/container/src/image/recipe/base.sh\`. Upstream has newer ones. Seen in $(run_url).

		\`\`\`text
		$1
		\`\`\`

		Nothing is broken: the pinned ones still work. Bump them with the next release of apvm, all at once, as each change makes every user's image anew. Read the digests and Composer's checksum from their sources, not from here, then run the workflow \`Container pins\` on the branch.

		This issue is closed when nothing is newer. Keep its title: the check finds it by that.
	BODY
}

# failed_body LINES — the text of the issue about jobs that failed.
failed_body() {
	cat <<-BODY
		The weekly check of the builds in a container failed in $(run_url).

		\`\`\`text
		$1
		\`\`\`

		- \`measure\`: an image can no longer be made (a pinned download is gone?), or costs another amount than \`crates/container/src/image/cost.rs\` tells.
		- \`disk\`, \`macos\`, \`windows\`: a plugin can no longer be built in a container, or something is left on the disk. If upstream changed, users see it too.

		A download limit of Docker Hub and a runner that was lost are no fault: run the job again. This issue is closed by the next run without a failure. Keep its title: the check finds it by that.
	BODY
}

# tell TITLE LINES BODY CLOSING — keeps the issue in step: BODY is the function that makes
# its text of LINES; without any, it is closed with CLOSING.
tell() {
	export ISSUE_TITLE=$1
	if [ -n "$2" ]; then
		put_issue "$("$3" "$2")" essence "This changed; the text above has the latest state ($(run_url))."
	else
		close_issue "$4 ($(run_url))."
	fi || {
		sync_failed
		return 1
	}
}

# tell_newer — see the usage.
tell_newer() {
	local lines
	lines=$(newer)
	echo "${lines:-every pin is the newest}"
	tell "Container builds: newer pins are there" "$lines" newer_body "Every pin is the newest"
}

# tell_failed JOB… — see the usage.
tell_failed() {
	local lines=
	[ $# = 0 ] || lines=$(printf 'failed: %s\n' "$@")
	echo "${lines:-every job succeeded}"
	tell "Container builds: the weekly check failed" "$lines" failed_body "Every job succeeded"
}

case "${1:-}" in
measure) measure ;;
newer) newer ;;
tell-newer | tell-failed)
	only_throwaway
	may_use_gh
	if [ "$1" = tell-newer ]; then tell_newer; else tell_failed "${@:2}"; fi
	;;
*)
	usage
	exit 2
	;;
esac
