#!/usr/bin/env bash
#
# builds.sh — real builds of real plugins with the apvm program and a real engine, on a CI
# runner (jobs `container-builds` of .github/workflows/ci.yml; `disk`, `macos` and `windows`
# of container-pins.yml). It changes the machine as ci.sh does, so it wants a throwaway one:
# elsewhere than in GitHub Actions APVM_E2E_THROWAWAY=1.
#
# Usage: APVM_E2E_CONTAINER=docker|podman builds.sh COMMAND, in this order
#   plugins    WP Rocket and Imagify at a fixed commit, from GitHub, with PHP 7.4. The
#              first one makes the image, the others use it.
#   compare    WP Rocket with the PHP of this machine, here and in a container: every file
#              must be the same, on Windows their names. Needs PHP; Composer is the
#              image's version.
#   hostile    A plugin whose npm and Composer scripts mean harm (folder hostile/).
#   killed     apvm killed (kill -9) in the middle of a build: nothing is left. With
#              Podman it prints the container's mounts and devices before (tell_mounts).
#   disk N     N builds of Imagify in a row: none may fail for space, and the engine
#              keeps the same images and hardly more than before them.
#   relayed ADDRESS  Builds with the Docker at ADDRESS, where a relay closes both ways when
#              one ends (F74 in the plan), without the image and with it: apvm must say so,
#              deliver nothing and keep no image. If the relay cuts nothing off any more, a
#              warning, and the zip must be whole. Removes the images.
#   clean      `apvm container clean`: the engine keeps what it did before the first build.
# On a runner whose own proxy keeps Podman's containers from GitHub a command ends early,
# with a warning and without failure: see unreachable_host.
#
# Environment: APVM (target/debug/apvm), RUNNER_TEMP (all is kept below it).
set -euo pipefail

# shellcheck source=tests/e2e/container/lib.sh
. "$(dirname -- "$0")/lib.sh"

APVM="${APVM:-$ROOT/target/debug/apvm}"
WORK="$STATE/builds"

# Commits of 2026-12, so that a build that fails is a fault of apvm's or of the internet's
WP_ROCKET=540f24715bb89c345fbfa3d88f1d21491b014ef3
IMAGIFY=94dd960feebdd2fa3fe35c44c6e9916ff333e2b6

# Of their 1577 and 737 files at least so many: a build can end well and lack some. A few
# more or less come with their libraries, which have no lock file
WP_ROCKET_FILES=1500
IMAGIFY_FILES=700

# By how much the engine's data may have grown, in bytes: its own databases do
SLACK=10000000
# The same after builds in a row. Right after each of 12 builds on GitHub Podman's data was
# between 573 and 647 MB, once 397 MB; one build that stays is more than 400 MB
SLACK_BUILDS=100000000

# usage — prints this file's header comment.
usage() {
	awk 'NR > 2 && /^#/ { sub(/^# ?/, ""); print; next } NR > 2 { exit }' "$0"
}

# apvm ARGUMENTS… — runs apvm with files of its own and without a token.
apvm() {
	env -u GITHUB_TOKEN -u GH_TOKEN APVM_CACHE_DIR="$WORK/cache" \
		APVM_INVENTORY="$WORK/inventory.json" APVM_LICENSES="$WORK/licenses.json" \
		"$APVM" "$@"
}

# is_network — whether the last build failed as a server or the network did, by its words.
is_network() {
	grep -qiE 'could not resolve host|temporary failure in name resolution|connection (reset|timed out)|operation timed out|ECONNRESET|ETIMEDOUT|EAI_AGAIN|socket hang up|curl(:| error) \(?(6|7|18|28|35|52|56|92)[^0-9]|HTTP/[0-9.]+"? (429|50[0-4])|returned error: (429|50[0-4])|npm (error|ERR!) (code E)?(429|50[0-4])|rate limit|toomanyrequests|temporary error \(try again later\)|early EOF|unexpected disconnect' \
		"$WORK/build.json"
}

# failed_host — prints the host that the last build could not reach, by its words. It
# names other addresses too, such as those of documentation.
failed_host() {
	local host
	host=$(grep -oiE '(connect to|resolve host:?|(downloading|request to|fetching) https://)[ ]*[a-z0-9-]+(\.[a-z0-9-]+)+' \
		"$WORK/build.json" | head -1 | grep -oiE '[a-z0-9-]+(\.[a-z0-9-]+)+$') || true
	echo "${host:-api.github.com}"
}

# an_image — prints the name of a build image that the engine has; fails if it has none.
an_image() {
	"$ENGINE" image ls --format '{{.Repository}}:{{.Tag}}' | grep -m1 '^localhost/apvm-build:'
}

# What tell_network runs: the resolver, the host's addresses, and a request to it. A Mac and
# Git's bash have no getent.
# shellcheck disable=SC2016 # for the inner shell
LOOK='cat /etc/resolv.conf
getent ahosts "$1" || nslookup "$1"
curl -sSv --connect-timeout 10 --max-time 20 -o /dev/null "https://$1/" 2>&1 | head -40'

# tell_network — prints how the host that failed looks from this machine and from a
# container of the engine, so that the log tells whose fault it is. Best effort.
tell_network() {
	local host image
	host=$(failed_host)
	echo "== $host from this machine"
	sh -c "$LOOK" look "$host" 2>&1 || true
	image=$(an_image) || true
	echo "== $host from a container of ${image:-no image: the build did not get that far}"
	# Without the variable Git's bash turns /… in arguments into paths of Windows
	[ -z "$image" ] ||
		MSYS_NO_PATHCONV=1 "$ENGINE" run --rm "$image" sh -c "$LOOK" look "$host" 2>&1 || true
}

# An address of the machine itself, or in a container of that one
LOOPBACK='(127(\.[0-9]+){3}|::1)'

# The status of a command that ends because this runner cannot test it, and the file that
# says so: both are needed (the trap at the end)
UNTESTED=75

# refused_host FILE — prints the host, if the build whose error is in FILE failed for
# nothing but refused connections to one host: Composer's downloader ended the step (100,
# also through a plugin's own script), and all it could not download was refused (curl's 7,
# in the words of one curl or another).
refused_host() {
	local errors hosts tries
	grep -qF 'failed with exit code Some(100)' "$1" || return 1
	grep -qE '^In CurlDownloader\.php line' "$1" || return 1
	! grep -qiE 'could not be downloaded|HTTP/[0-9.]+"? [45]' "$1" || return 1
	errors=$(grep -oiE 'curl error [0-9]+' "$1" | sort -u) || return 1
	[ "$errors" = "curl error 7" ] || return 1
	tries=$(grep -oE 'Failed to connect to [a-z0-9.-]+(:| port )[0-9]+ after .*' "$1") || return 1
	! grep -qvE ' ms: (Could not connect to server|Connection refused) *$' <<<"$tries" || return 1
	hosts=$(awk '{ sub(/:.*/, "", $5); print $5 }' <<<"$tries" | sort -u)
	[ "$(wc -l <<<"$hosts")" -eq 1 ] || return 1
	echo "$hosts"
}

# is_loopback_here HOST — whether this machine has nothing but addresses of itself for it.
is_loopback_here() {
	local found
	found=$(getent ahosts "$1" | awk '{ print $1 }') || return 1
	# No address at all is an empty line, which is none either
	! grep -qvxE "$LOOPBACK" <<<"$found"
}

# is_loopback_in_container HOST — whether a container is sent to itself for HOST and is
# refused there; prints curl's line. Asked ten times, as it has a second resolver, and the
# one that answers first counts.
is_loopback_in_container() {
	local image said
	image=$(an_image) || return 1
	# shellcheck disable=SC2016 # for the shell in the container
	said=$("$ENGINE" run --rm "$image" sh -c 'for try in 1 2 3 4 5 6 7 8 9 10; do
		curl -sv --connect-timeout 5 --max-time 10 -o /dev/null "https://$1/" 2>&1
	done; true' ask "$1") || return 1
	grep -m1 -E "connect to $LOOPBACK port [0-9]+ .*failed: Connection refused" <<<"$said"
}

# unreachable_host FILE — prints the host, if the build whose error is in FILE failed
# because of this runner. Some of GitHub's have a proxy of their own at 127.0.0.2, to which
# their resolver sends api.github.com. A rootless Podman's containers ask that resolver
# too, and look for the proxy in themselves; Docker leaves such a resolver out. All of it
# is measured, so that no fault of apvm's gets by. No way around the proxy is taken: what
# it is for is not known.
unreachable_host() {
	local host
	[ "$ENGINE" = podman ] || return 1
	host=$(refused_host "$1") || return 1
	is_loopback_here "$host" || return 1
	is_loopback_in_container "$host" >&2 || return 1
	echo "$host"
}

# end_untested HOST WHAT — ends the script as one that could not be tested here.
end_untested() {
	echo "::warning title=Not tested on this runner::\`$TASK\` ended at: $2. The runner sends $1 to a proxy of its own at 127.0.0.x, which Podman's containers cannot reach. Not checked: the rest of this command. The same with Docker and the tests of the job Container (podman) do not depend on it" >&2
	touch "$WORK/untested"
	exit "$UNTESTED"
}

# build PLUGIN REF OPTIONS… — builds, and prints the path of the zip. What apvm says goes
# to stderr, its JSON to $WORK/build.json. Once more, and with a warning in the run, if a
# download failed: a build needs some hundred from GitHub, npm and Packagist. After a
# pause, as such a failure may last. If it is this runner's (unreachable_host), the script
# ends.
build() {
	local out="$WORK/out" started=$SECONDS try host
	for try in 1 2; do
		rm -rf "$out"
		apvm build "$1" "$2" "$out" --json "${@:3}" >"$WORK/build.json" && break
		cat "$WORK/build.json" >&2
		tell_disk >&2 || true
		! is_network || tell_network >&2
		jq -r '.error.message // empty' "$WORK/build.json" >"$WORK/error" || true
		! host=$(unreachable_host "$WORK/error") || end_untested "$host" "$*"
		if [ "$try" = 2 ] || ! is_network; then
			fail "Build failed" "$*"
		fi
		echo "::warning title=Built again::a download failed: $*" >&2
		sleep 120
	done
	echo "$*: $((SECONDS - started)) s" >&2
	# jq on Windows ends lines as Windows does
	jq -er '.artifacts[0].path' "$WORK/build.json" | tr -d '\r'
}

# in_container — whether the last build ran in a container of the engine.
in_container() {
	jq -e --arg engine "$ENGINE" '.container.engine == $engine' "$WORK/build.json" >/dev/null ||
		fail "Not in a container" "$(jq -c .container "$WORK/build.json")"
}

# on_system — whether the last build ran without a container.
on_system() {
	jq -e 'has("container") and .container == null' "$WORK/build.json" >/dev/null ||
		fail "Not on the system" "$(jq -c .container "$WORK/build.json")"
}

# unpack ZIP FOLDER — unpacks into a new folder.
unpack() {
	rm -rf "$2"
	mkdir -p "$2"
	unzip -q "$1" -d "$2"
}

# new_repo FOLDER — a repository whose files stay as they are: Git for Windows would change
# the ends of their lines, and warn for each.
new_repo() {
	git init -q "$1"
	git -C "$1" config core.autocrlf false
}

# cloned REPOSITORY COMMIT FOLDER — a clone of a public repository of wp-media at a commit.
# GitHub is asked three times at most.
cloned() {
	local try
	[ ! -d "$3" ] || return 0
	new_repo "$3"
	git -C "$3" remote add origin "https://github.com/wp-media/$1.git"
	for try in 1 2 3; do
		! git -C "$3" fetch -q --depth 1 origin "$2" || break
		if [ "$try" = 3 ]; then
			# A later command would take it for a clone
			rm -rf "$3"
			fail "No clone" "$1 could not be fetched from GitHub"
		fi
		sleep 30
	done
	git -C "$3" checkout -q -b e2e FETCH_HEAD
}

# commit FOLDER TEXT — commits all changes, with an author of its own.
commit() {
	git -C "$1" add -A
	git -C "$1" -c user.name=e2e -c user.email=e2e@example.test -c commit.gpgsign=false \
		commit -qm "$2"
}

# tell_disk — prints what is free, in bytes and in files, and what the engine keeps.
tell_disk() {
	df -h "$WORK"
	df -i "$WORK"
	! is_linux || echo "$ENGINE keeps $(mb "$(kept)")"
}

# is_empty — whether the engine has no container of a build and no volume. One that does
# not answer prints none either, so its status counts.
is_empty() {
	local containers volumes
	containers=$("$ENGINE" ps -aq --filter label=dev.apvm.container) || return 1
	volumes=$("$ENGINE" volume ls -q) || return 1
	[ -z "$containers$volumes" ]
}

# nothing_is_left AFTER — fails unless is_empty within 30 s.
nothing_is_left() {
	within 30 is_empty || {
		"$ENGINE" ps -a || true
		"$ENGINE" volume ls || true
		fail "Something is left" "after $1, or $ENGINE does not answer: see above"
	}
	echo "nothing is left after $1"
}

# kept_at_rest — prints what the engine keeps once that falls no more, or after 2 minutes.
# Right after a build Podman has no container any more, but some hundred MB beside its images
# that go later: the next build on GitHub took the less new space, the more there were.
kept_at_rest() {
	local now before try
	before=$(kept) || return 1
	for try in {1..24}; do
		sleep 5
		now=$(kept) || return 1
		[ $((before - now)) -gt 1000000 ] || break
		before=$now
	done
	echo "$now"
}

# not_grown NAME BEFORE SLACK — fails if the engine keeps over SLACK bytes more than BEFORE,
# also after 2 minutes, or if one of the numbers is not known. Less is fine: BEFORE may have
# had something that the engine was about to remove.
not_grown() {
	local now try
	[[ "$2" =~ ^[0-9]+$ ]] || fail "Size not known" "$1: before it was '$2'"
	for try in {0..24}; do
		[ "$try" = 0 ] || sleep 5
		now=$(kept) || fail "Size not known" "$1: $ENGINE's data was not found"
		[ $((now - $2)) -gt "$3" ] || break
	done
	echo "$1: $ENGINE keeps $(mb "$now"), before $(mb "$2")"
	[ $((now - $2)) -gt "$3" ] || return 0
	"$ENGINE" system df -v || true
	fail "The engine's data grew" "$1: $(mb "$now") instead of $(mb "$2")"
}

# images_kept — prints the ids of all images that the engine has; fails if it does not
# answer or has none.
images_kept() {
	local images
	images=$("$ENGINE" image ls -q --no-trunc) || return 1
	[ -n "$images" ] || return 1
	LC_ALL=C sort -u <<<"$images"
}

# same_images NAME BEFORE — fails unless the engine has the images BEFORE (images_kept).
same_images() {
	local now
	now=$(images_kept) || fail "Images not known" "$1: $ENGINE does not answer or has none"
	[ "$now" = "$2" ] || {
		"$ENGINE" image ls -a || true
		fail "The engine's images changed" "$1: $(xargs <<<"$now") instead of $(xargs <<<"$2")"
	}
}

# files FOLDER — prints the names of all files in it.
files() {
	(cd "$1" && find . -type f | LC_ALL=C sort)
}

# has_files FOLDER LEAST — prints how many files are in it; fails if there are fewer.
has_files() {
	local number
	number=$(files "$1" | wc -l | tr -d ' ')
	[ "$number" -ge "$2" ] || fail "Files are missing" "$1 has $number, not $2 or more"
	echo "$number"
}

# plugins — see the usage.
plugins() {
	local zip
	rm -rf "$WORK"
	mkdir -p "$WORK"
	apvm config set container-engine "$ENGINE"
	apvm container clean
	! is_linux || kept >"$WORK/before"
	zip=$(build wp-rocket "commit:$WP_ROCKET" --container)
	in_container
	unpack "$zip" "$WORK/wp-rocket"
	has_files "$WORK/wp-rocket" "$WP_ROCKET_FILES"
	# Composer's own check of the PHP on a site: nothing in the zip needs a newer one
	grep -F 70400 "$WORK/wp-rocket/wp-rocket/vendor/composer/platform_check.php"
	zip=$(build imagify "commit:$IMAGIFY" --container)
	in_container
	unpack "$zip" "$WORK/imagify"
	has_files "$WORK/imagify" "$IMAGIFY_FILES"
	grep -F 'Plugin Name: Imagify' "$WORK/imagify/imagify/imagify.php"
	nothing_is_left "two builds"
}

# image_composer — makes the image's Composer the `composer` of this shell: another version
# writes other files.
image_composer() {
	local url sha256 bin="$WORK/bin" base="$SOURCES/image/recipe/base.sh"
	url=$(grep -oE 'https://getcomposer.org/download/[0-9.]+/composer.phar' "$base")
	sha256=$(grep -oE '[0-9a-f]{64}  /usr/local/bin/composer' "$base")
	mkdir -p "$bin"
	fetch "$url" "${sha256%% *}" "$bin/composer"
	chmod +x "$bin/composer"
	if is_windows; then
		# What cmd finds, and a path without the colon of a drive
		echo '@php "%~dp0composer" %*' >"$bin/composer.bat"
		bin=$(cygpath -u "$bin")
	fi
	export PATH="$bin:$PATH"
}

# has_extension NAME — whether PHP has it.
has_extension() {
	php -r "exit(extension_loaded('$1') ? 0 : 1);"
}

# add_extensions — on Windows, turns on what the image's PHP has and the runner's php.ini
# leaves out: Composer refuses libraries that ask for it. Only for this shell's programs.
add_extensions() {
	local name wanted="curl fileinfo mbstring openssl sodium" ini="$WORK/php"
	is_windows || return 0
	mkdir -p "$ini"
	: >"$ini/apvm.ini"
	for name in $wanted; do
		has_extension "$name" || echo "extension=$name" | tee -a "$ini/apvm.ini"
	done
	# PHP reads this folder after its php.ini
	PHP_INI_SCAN_DIR=$(cygpath -w "$ini")
	export PHP_INI_SCAN_DIR
	for name in $wanted; do
		has_extension "$name" || fail "No extension" "$name: $(php --ini)"
	done
}

# differences ARGUMENTS… — writes what diff finds to $WORK/diff. An error of diff's (2) is
# not "no difference".
differences() {
	local status=0
	diff "$@" >"$WORK/diff" || status=$?
	[ "$status" -lt 2 ] || fail "Nothing was compared" "diff ended with $status: see above"
}

# both_ways PHP CLONE — builds a clone of WP Rocket in a container and here, and writes
# what differs to $WORK/diff: nothing, if all is well. On Windows only the names count:
# Composer writes some files in another way there. The others are printed.
both_ways() {
	local zip
	zip=$(build wp-rocket HEAD --repo "$2" --container)
	in_container
	[ "$(jq -r .container.php "$WORK/build.json" | tr -d '\r')" = "$1" ] || fail "Another PHP" "not $1"
	unpack "$zip" "$WORK/in-container"
	zip=$(build wp-rocket HEAD --repo "$2" --no-container)
	on_system
	unpack "$zip" "$WORK/on-system"
	if is_windows; then
		files "$WORK/on-system" >"$WORK/on-system.txt"
		files "$WORK/in-container" >"$WORK/in-container.txt"
		differences "$WORK/on-system.txt" "$WORK/in-container.txt"
		diff -rq "$WORK/on-system" "$WORK/in-container" | head -20 || true
	else
		differences -r "$WORK/on-system" "$WORK/in-container"
	fi
}

# compare — see the usage. WP Rocket has no lock file: a library that is released between
# the two builds makes a difference that is nobody's fault, and that is gone the next time.
compare() {
	local php try number what="files" clone="$WORK/clone-rocket"
	php=$(php -r 'echo PHP_MAJOR_VERSION, ".", PHP_MINOR_VERSION;')
	image_composer
	add_extensions
	cloned wp-rocket "$WP_ROCKET" "$clone"
	sed "s/^\( \* Requires PHP:\).*/\1 $php/" "$clone/wp-rocket.php" >"$WORK/main.php"
	cp "$WORK/main.php" "$clone/wp-rocket.php"
	grep -F "Requires PHP: $php" "$clone/wp-rocket.php"
	commit "$clone" "test: need PHP $php"
	for try in 1 2; do
		both_ways "$php" "$clone"
		[ -s "$WORK/diff" ] || break
		head -c 20000 "$WORK/diff"
		[ "$try" = 1 ] ||
			fail "Two results" "WP Rocket in a container is not what this machine builds"
		echo "::warning title=Compared again::two results: a library released just now?"
	done
	number=$(has_files "$WORK/on-system" "$WP_ROCKET_FILES")
	! is_windows || what="names of files, their content is not compared"
	echo "PHP $php: the same $number $what"
}

# hostile_repo MODE CANARY — a repository of the plugin in hostile/ in the given mode.
hostile_repo() {
	rm -rf "$WORK/hostile"
	cp -R "$ROOT/tests/e2e/container/hostile" "$WORK/hostile"
	echo "$1" >"$WORK/hostile/mode"
	echo "$2" >"$WORK/hostile/target"
	new_repo "$WORK/hostile"
	commit "$WORK/hostile" "test: $1"
}

# attempt OPTIONS… — builds the hostile plugin; what apvm says goes to $WORK/said.
attempt() {
	rm -rf "$WORK/out"
	apvm build imagify HEAD "$WORK/out" --repo "$WORK/hostile" --container "$@" >"$WORK/said" 2>&1
}

# has_none ARGUMENTS… — whether grep finds nothing. An error of grep's (2) is not that.
has_none() {
	local status=0
	grep "$@" || status=$?
	[ "$status" = 1 ]
}

# is_refusal REASON — fails unless the last attempt has REASON in what apvm said, delivered
# nothing, and sent no control character to the terminal.
is_refusal() {
	local out="$WORK/out" said="$WORK/said"
	tail -c 3000 "$said" | cat -v
	grep -qF -- "$1" "$said" || fail "Another error" "without '$1'"
	[ -z "$(ls -A "$out" 2>/dev/null)" ] || fail "It was delivered" "$(ls -A "$out")"
	LC_ALL=C has_none -q "$(printf '[\001-\010\013-\037]')" "$said" || fail "Control characters" "see above"
	# What a step prints is kept to 4 MiB for each stream
	[ "$(wc -c <"$said")" -lt 10000000 ] || fail "Too much output" "$(wc -c <"$said") bytes"
}

# refused REASON OPTIONS… — an attempt that must fail with REASON.
refused() {
	! attempt "${@:2}" || fail "It was built" "$(cat "$WORK/hostile/mode")"
	is_refusal "$1"
}

# What try.sh tells of the one attempt that must work: else no other one means anything
CONTROL="it could read its own files"

# tried_all RESULTS — fails unless each script of the hostile plugin made all its attempts,
# and could do nothing but what CONTROL says.
tried_all() {
	local script
	for script in npm composer build; do
		if ! grep -xF "ran as $script" "$1" || ! grep -xF "tried all as $script" "$1"; then
			fail "It did not try all" "no whole results of $script"
		fi
	done
	[ "$(grep -cxF "$CONTROL" "$1")" = 3 ] || fail "Its attempts do not work" "not 3 times: $CONTROL"
	! grep -F "it could" "$1" | grep -vxF "$CONTROL" || fail "A script got out" "see above"
}

# hostile — see the usage.
hostile() {
	local canary secret zip mode
	secret="canary$(openssl rand -hex 16)"
	canary="$HOME/apvm-e2e-canary"
	echo "$secret" >"$canary"

	hostile_repo probe "$canary"
	refused "--trust-fork"
	# Seen by apvm itself; its scripts must see neither
	export APVM_E2E_CANARY="$secret" GH_ENTERPRISE_TOKEN="$secret"
	zip=$(build imagify HEAD --repo "$WORK/hostile" --container --trust-fork)
	in_container
	unpack "$zip" "$WORK/hostile-zip"
	tried_all "$WORK/hostile-zip/imagify/results"
	has_none -rF "$secret" "$WORK/hostile-zip" || fail "A script got a secret" "see above"

	for mode in "link there is no file" "slip holds a symbolic link" "loud u{1b}]52;c;"; do
		hostile_repo "${mode%% *}" "$canary"
		refused "${mode#* }" --trust-fork
	done
	unset APVM_E2E_CANARY GH_ENTERPRISE_TOKEN
	rm -f "$canary"
	nothing_is_left "hostile builds"
}

# is_building — whether a container of a build runs the plugin's own script.
is_building() {
	[ -n "$("$ENGINE" ps -q --filter label=dev.apvm.container)" ] &&
		grep -q "Building Imagify" "$WORK/killed"
}

# What REPORT and OTHERS of crates/container/src/run/mounts.rs read: the mounts, the devices,
# and what tells a device by its numbers (these lines with a #).
# shellcheck disable=SC2016 # for the shell in the container
MOUNTS='cat /proc/self/mountinfo
find / /run /run/secrets /tmp /var/tmp /work -xdev "(" -type b -o -type c ")" -print 2>/dev/null
for entry in /dev/* /dev/.[!.]* /dev/..?*; do
	case $entry in "/dev/.[!.]*" | "/dev/..?*") continue ;; esac
	find "$entry" "(" -type b -o -type c ")" -print 2>/dev/null || echo "$entry"
done
stat -c "# %n %t:%T" /dev/null /dev/zero /dev/full /dev/random /dev/urandom /dev/tty
read -r pid _ </proc/self/stat
echo "# process $pid is $$"'

# tell_mounts — prints that of the running build's container, as run/fixtures/podmans.txt has
# it: what apvm judges by there is not known for every Podman. Best effort, 20 kB at most.
tell_mounts() {
	local id
	id=$("$ENGINE" ps -q --filter label=dev.apvm.container | head -1)
	{
		echo "== $("$ENGINE" info --format '{{.Host.Distribution.Distribution}} {{.Host.Distribution.Version}}, Podman {{.Version.Version}}, rootless {{.Host.Security.Rootless}}, {{.Host.OCIRuntime.Package}}')"
		MSYS_NO_PATHCONV=1 "$ENGINE" exec "$id" sh -c "$MOUNTS"
		echo "== end"
	} 2>&1 | head -c 20000 || true
}

# killed — see the usage.
killed() {
	local apvm
	cloned imagify-plugin "$IMAGIFY" "$WORK/clone-imagify"
	# Not the function: that would be a shell, and apvm its child
	APVM_CACHE_DIR="$WORK/cache" APVM_INVENTORY="$WORK/inventory.json" \
		APVM_LICENSES="$WORK/licenses.json" "$APVM" build imagify HEAD "$WORK/out-killed" \
		--repo "$WORK/clone-imagify" --container --verbose >"$WORK/killed" 2>&1 &
	apvm=$!
	within 120 is_building || {
		cat "$WORK/killed"
		fail "No build to kill" "it did not get that far"
	}
	if [ "$ENGINE" = podman ]; then tell_mounts; else sleep 3; fi
	kill -9 "$apvm" || fail "Nothing was killed" "the build ended before"
	wait "$apvm" 2>/dev/null || true
	nothing_is_left "a killed apvm"
	[ ! -e "$WORK/out-killed" ] || [ -z "$(ls -A "$WORK/out-killed")" ] ||
		fail "It was delivered" "$(ls -A "$WORK/out-killed")"
}

# is_cut_off ADDRESS — builds the hostile plugin through the relay at ADDRESS: whether it
# was cut off, as apvm must then say. A relay that somebody repaired is no fault of apvm's:
# a warning, if the zip is whole.
is_cut_off() {
	if ! DOCKER_HOST=$1 attempt --trust-fork; then
		is_refusal "the connection to the engine ended before the command did"
		return 0
	fi
	unpack "$WORK"/out/*.zip "$WORK/relayed"
	tried_all "$WORK/relayed/imagify/results"
	echo "::warning title=The relay cuts nothing off::a build through $1 was whole: is F74 of the plan over there? Then this step can go" >&2
	return 1
}

# relayed ADDRESS — see the usage.
relayed() {
	local left
	mkdir -p "$WORK"
	apvm config set container-engine docker
	apvm container clean
	hostile_repo probe none
	# A script of the image that was cut off once made an image of nothing
	if is_cut_off "$1"; then
		left=$(docker image ls -q localhost/apvm-build)
		[ -z "$left" ] || fail "An image of a step that was cut off" "$left"
	fi
	build imagify HEAD --repo "$WORK/hostile" --container --trust-fork
	in_container
	# Now with the image: a step that is cut off is no step that is done. Another commit, or
	# the build could come from the cache
	hostile_repo probe other
	is_cut_off "$1" || true
	apvm container clean
	nothing_is_left "a build behind a relay"
}

# watch_disk FILE — writes the least free bytes of the disk to FILE, until it is stopped.
watch_disk() {
	local free least
	least=$(($(stat -f -c '%a * %S' "$WORK")))
	while :; do
		free=$(($(stat -f -c '%a * %S' "$WORK")))
		[ "$free" -ge "$least" ] || least=$free
		echo "$least" >"$1.new"
		mv "$1.new" "$1"
		sleep 0.2
	done
}

# disk N — see the usage. A cause seen in the lab was its own quota, on btrfs (F61); this
# is for the file system of the runner, ext4.
disk() {
	local n before images start watcher status
	df -T "$WORK"
	cloned imagify-plugin "$IMAGIFY" "$WORK/clone-imagify"
	before=$(kept_at_rest) || fail "Size not known" "before the builds: $ENGINE's data was not found"
	images=$(images_kept) || fail "Images not known" "before the builds: $ENGINE does not answer or has none"
	for n in $(seq "$1"); do
		start=$(($(stat -f -c '%a * %S' "$WORK")))
		watch_disk "$WORK/least" 2>/dev/null &
		watcher=$!
		# In a shell of its own, as it ends that when it fails
		(build imagify HEAD --repo "$WORK/clone-imagify" --container >/dev/null) || {
			status=$?
			kill "$watcher"
			[ "$status" != "$UNTESTED" ] || exit "$UNTESTED"
			fail "Build $n of $1 failed" "see above; least free: $(mb "$(cat "$WORK/least")")"
		}
		kill "$watcher"
		wait "$watcher" 2>/dev/null || true
		echo "build $n of $1: took up to $(mb $((start - $(cat "$WORK/least")))), $ENGINE keeps $(mb "$(kept)")"
	done
	nothing_is_left "$1 builds"
	same_images "after $1 builds" "$images"
	not_grown "after $1 builds" "$before" "$SLACK_BUILDS"
}

# clean — see the usage.
clean() {
	apvm container
	apvm container clean
	not_grown "after clean" "$(cat "$WORK/before")" "$SLACK"
}

TASK=${1:-}
rm -f "$WORK/untested"
trap '[ $? != "$UNTESTED" ] || [ ! -e "$WORK/untested" ] || exit 0' EXIT
only_throwaway
use_session
case "${1:-}" in
plugins | compare | hostile | killed | clean) "$1" ;;
disk) disk "${2:?is the number of builds}" ;;
relayed) relayed "${2:?is an address of Docker}" ;;
*)
	usage
	exit 2
	;;
esac
