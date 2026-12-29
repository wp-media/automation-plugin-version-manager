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
#              keeps no more than before them.
#   relayed ADDRESS  Builds with the Docker at ADDRESS, where a relay closes both ways when
#              one ends (F74 in the plan), without the image and with it: apvm must say so,
#              deliver nothing and keep no image. Removes the images.
#   clean      `apvm container clean`: the engine keeps what it did before the first build.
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

# By how much the engine's data may differ, in bytes: its own databases grow and shrink
SLACK=10000000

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
	image=$("$ENGINE" image ls --format '{{.Repository}}:{{.Tag}}' | grep -m1 '^localhost/apvm-build:') || true
	echo "== $host from a container of ${image:-no image: the build did not get that far}"
	# Without the variable Git's bash turns /… in arguments into paths of Windows
	[ -z "$image" ] ||
		MSYS_NO_PATHCONV=1 "$ENGINE" run --rm "$image" sh -c "$LOOK" look "$host" 2>&1 || true
}

# build PLUGIN REF OPTIONS… — builds, and prints the path of the zip. What apvm says goes
# to stderr, its JSON to $WORK/build.json. Once more, and with a warning in the run, if a
# download failed: a build needs some hundred from GitHub, npm and Packagist. After a
# pause, as such a failure has lasted for 45 s.
build() {
	local out="$WORK/out" started=$SECONDS try
	for try in 1 2; do
		rm -rf "$out"
		apvm build "$1" "$2" "$out" --json "${@:3}" >"$WORK/build.json" && break
		cat "$WORK/build.json" >&2
		tell_disk >&2 || true
		! is_network || tell_network >&2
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
cloned() {
	[ ! -d "$3" ] || return 0
	new_repo "$3"
	git -C "$3" remote add origin "https://github.com/wp-media/$1.git"
	git -C "$3" fetch -q --depth 1 origin "$2"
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

# is_empty — whether the engine has no container of a build and no volume.
is_empty() {
	[ -z "$("$ENGINE" ps -aq --filter label=dev.apvm.container)$("$ENGINE" volume ls -q)" ]
}

# nothing_is_left AFTER — fails unless is_empty within 30 s.
nothing_is_left() {
	within 30 is_empty || {
		"$ENGINE" ps -a
		"$ENGINE" volume ls
		fail "Something is left" "after $1"
	}
	echo "nothing is left after $1"
}

# same_size NAME WANTED — fails if what the engine keeps is not WANTED bytes, more or less.
# It may take some seconds to let go of all.
same_size() {
	local now try
	for try in 1 2 3 4 5 6; do
		now=$(kept)
		[ $((now - $2)) -gt $SLACK ] || break
		[ "$try" = 6 ] || sleep 5
	done
	echo "$1: $ENGINE keeps $(mb "$now"), before $(mb "$2")"
	if [ $((now - $2)) -gt $SLACK ] || [ $(($2 - now)) -gt $SLACK ]; then
		"$ENGINE" system df -v
		fail "The engine's data changed" "$1: $(mb "$now") instead of $(mb "$2")"
	fi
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
	# Composer's own check of the PHP on a site: nothing in the zip needs a newer one
	grep -F 70400 "$WORK/wp-rocket/wp-rocket/vendor/composer/platform_check.php"
	zip=$(build imagify "commit:$IMAGIFY" --container)
	in_container
	unpack "$zip" "$WORK/imagify"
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

# files FOLDER — prints the names of all files in it.
files() {
	(cd "$1" && find . -type f | LC_ALL=C sort)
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
	unpack "$zip" "$WORK/on-system"
	if is_windows; then
		files "$WORK/on-system" >"$WORK/on-system.txt"
		files "$WORK/in-container" >"$WORK/in-container.txt"
		diff "$WORK/on-system.txt" "$WORK/in-container.txt" >"$WORK/diff" || true
		diff -rq "$WORK/on-system" "$WORK/in-container" | head -20 || true
	else
		diff -r "$WORK/on-system" "$WORK/in-container" >"$WORK/diff" || true
	fi
}

# compare — see the usage. WP Rocket has no lock file: a library that is released between
# the two builds makes a difference that is nobody's fault, and that is gone the next time.
compare() {
	local php try clone="$WORK/clone-rocket"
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
	echo "PHP $php: the same $(files "$WORK/on-system" | wc -l | tr -d ' ') files"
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

# refused REASON — builds the hostile plugin, which must fail with REASON in what apvm
# says, deliver nothing, and send no control character to the terminal.
refused() {
	local out="$WORK/out" said="$WORK/said"
	rm -rf "$out"
	! apvm build imagify HEAD "$out" --repo "$WORK/hostile" --container "${@:2}" >"$said" 2>&1 ||
		fail "It was built" "$(cat "$WORK/hostile/mode")"
	tail -c 3000 "$said" | cat -v
	grep -qF -- "$1" "$said" || fail "Another error" "without '$1'"
	[ -z "$(ls -A "$out" 2>/dev/null)" ] || fail "It was delivered" "$(ls -A "$out")"
	! LC_ALL=C grep -q "$(printf '[\001-\010\013-\037]')" "$said" || fail "Control characters" "see above"
	# What a step prints is kept to 4 MiB for each stream
	[ "$(wc -c <"$said")" -lt 10000000 ] || fail "Too much output" "$(wc -c <"$said") bytes"
}

# hostile — see the usage.
hostile() {
	local canary secret zip script mode results="$WORK/hostile-zip/imagify/results"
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
	for script in npm composer build; do
		grep -F "ran as $script" "$results" || fail "It did not try" "no results of $script"
	done
	! grep -F "it could" "$results" || fail "A script got out" "see above"
	! grep -rF "$secret" "$WORK/hostile-zip" || fail "A script got a secret" "see above"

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

# relayed ADDRESS — see the usage.
relayed() {
	local said="the connection to the engine ended before the command did"
	mkdir -p "$WORK"
	apvm config set container-engine docker
	apvm container clean
	hostile_repo probe none
	# A script of the image that was cut off once made an image of nothing
	DOCKER_HOST=$1 refused "$said" --trust-fork
	[ -z "$(docker image ls -q localhost/apvm-build)" ] ||
		fail "An image of a step that was cut off" "$(docker image ls localhost/apvm-build)"
	build imagify HEAD --repo "$WORK/hostile" --container --trust-fork
	in_container
	# Now with the image: a step that is cut off is no step that is done. Another commit, or
	# the build could come from the cache
	hostile_repo probe other
	DOCKER_HOST=$1 refused "$said" --trust-fork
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
	local n before start watcher
	df -T "$WORK"
	cloned imagify-plugin "$IMAGIFY" "$WORK/clone-imagify"
	before=$(kept)
	for n in $(seq "$1"); do
		start=$(($(stat -f -c '%a * %S' "$WORK")))
		watch_disk "$WORK/least" 2>/dev/null &
		watcher=$!
		# In a shell of its own, as it ends that when it fails
		(build imagify HEAD --repo "$WORK/clone-imagify" --container >/dev/null) || {
			kill "$watcher"
			fail "Build $n of $1 failed" "see above; least free: $(mb "$(cat "$WORK/least")")"
		}
		kill "$watcher"
		wait "$watcher" 2>/dev/null || true
		echo "build $n of $1: took up to $(mb $((start - $(cat "$WORK/least")))), $ENGINE keeps $(mb "$(kept)")"
	done
	nothing_is_left "$1 builds"
	same_size "after $1 builds" "$before"
}

# clean — see the usage.
clean() {
	apvm container
	apvm container clean
	same_size "after clean" "$(cat "$WORK/before")"
}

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
